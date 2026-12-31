//! JumpListEdit — a jump list editor for Windows.
//!
//! GUI: the left panel lists the programs that have jump lists on this
//! machine (identity → CRC-64 → file name, no COM involved); selecting one
//! shows its DestList entries in the center, which can be edited or
//! deleted. Edits are staged in memory and written by the Save action
//! (in-place, each save leaves a timestamped `.bak` backup). Any
//! `.automaticDestinations-ms` file can also be opened directly.
//!
//! The UI has a menu bar (file / edit / view: theme and language), a
//! toolbar, a per-entry right-click menu, a light/dark/system theme and
//! Chinese/English localization (first launch follows the Windows display
//! language). Settings persist to `%APPDATA%\JumpListEdit\settings.ini`.
//!
//! CLI helpers:
//!   JumpListEdit --dump <file>
//!   JumpListEdit --roundtrip <src> <out>
//!   JumpListEdit --scan
//!   JumpListEdit --remove <file> <substr>

#![windows_subsystem = "windows"]

mod apps;
mod cfb;
mod destlist;
mod i18n;
mod lnk;
mod settings;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui;

// ---------------------------------------------------------------- worker (scan only)

enum WorkerMsg {
    Scanned(Vec<apps::AppEntry>),
    Crashed,
    /// Background result of the "select invalid items" path check.
    Invalid(PathBuf, Vec<usize>),
    /// Background result: (generation, invalid rows, volume-mismatch rows,
    /// LNK-target-mismatch rows).
    Validity(u64, Vec<usize>, Vec<usize>, Vec<usize>),
}

fn worker_main(msg_tx: mpsc::Sender<WorkerMsg>, t: i18n::Strings) {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        apps::scan_machine(&t)
    }));
    match res {
        Ok(entries) => {
            let _ = msg_tx.send(WorkerMsg::Scanned(entries));
        }
        Err(_) => {
            let _ = msg_tx.send(WorkerMsg::Crashed);
        }
    }
}

// ---------------------------------------------------------------- file document

struct FileDoc {
    path: PathBuf,
    streams: Vec<cfb::Stream>,
    dest: destlist::DestList,
    dest_idx: usize,
    /// Header label shown above the entry table.
    label: String,
    /// Staged LNK target sync: (entry number, old path, new path). The old
    /// path lets the CustomDestinations twin locate its record.
    pending_renames: Vec<(u32, String, String)>,
    /// Staged removal of records in the CustomDestinations twin: target
    /// paths whose LNK records must be dropped when the document is saved.
    pending_cust_deletes: Vec<String>,
}

fn load_file_doc(path: &Path, label: String, t: &i18n::Strings) -> Result<FileDoc, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let streams = cfb::read_cfb(&data)?;
    let dest_idx = streams
        .iter()
        .position(|s| s.name.eq_ignore_ascii_case("DestList"))
        .ok_or(t.no_destlist_stream)?;
    let dest = destlist::DestList::parse(&streams[dest_idx].data)?;
    Ok(FileDoc {
        path: path.to_path_buf(),
        streams,
        dest,
        dest_idx,
        label,
        pending_renames: Vec::new(),
        pending_cust_deletes: Vec::new(),
    })
}

/// Rewrite the file in place. Every write first copies the current
/// on-disk bytes to a timestamped backup `<name>.<time>.bak`.
fn save_doc(doc: &FileDoc, t: &i18n::Strings) -> Result<(PathBuf, Vec<String>), String> {
    let bak = make_backup(&doc.path, t.backup_failed, t)?;
    let mut streams = doc.streams.clone();
    streams[doc.dest_idx].data = doc.dest.to_bytes();
    let mut warnings: Vec<String> = Vec::new();
    for (num, _old, new_path) in &doc.pending_renames {
        let hex = format!("{num:x}");
        match streams.iter().position(|s| s.name.eq_ignore_ascii_case(&hex)) {
            Some(pos) => match lnk::sync_stream_target(&streams[pos].data, new_path, t) {
                Ok(Some(patched)) => streams[pos].data = patched,
                Ok(None) => {}
                Err(e) => warnings.push(tr(t.lnk_sync_failed, &[&num.to_string(), &e])),
            },
            None => warnings.push(tr(t.lnk_stream_missing, &[&num.to_string(), &hex])),
        }
    }
    let bytes = cfb::write_cfb(&streams, "Root Entry")?;
    std::fs::write(&doc.path, bytes).map_err(|e| tr(t.write_failed, &[&e]))?;
    // Pinned items (菜单"固定"区) live in a sibling CustomDestinations file,
    // not in this CFB. Sync staged renames there when such a file exists.
    let renames: Vec<(String, String)> = doc
        .pending_renames
        .iter()
        .map(|&(_, ref old, ref new)| (old.clone(), new.clone()))
        .collect();
    if !renames.is_empty() {
        match sync_custom_destinations(&doc.path, &renames, t) {
            Ok(Some(mut w)) => warnings.append(&mut w),
            Ok(None) => {}
            Err(e) => warnings.push(tr(t.cust_sync_failed, &[&e])),
        }
    }
    if !doc.pending_cust_deletes.is_empty() {
        if let Err(e) = cust_remove_records(&doc.path, &doc.pending_cust_deletes, t) {
            warnings.push(tr(t.cust_sync_delete_failed, &[&e]));
        }
    }
    Ok((bak, warnings))
}

// ------------------------------------------------- CustomDestinations sync

/// LNK header signature: HeaderSize=0x4c followed by the shell link CLSID
/// {00021401-0000-0000-C000-000000000046}. Used to locate records in a
/// CustomDestinations file, which stores raw LNK records back to back.
const LNK_SIGNATURE: [u8; 8] = [0x4c, 0x00, 0x00, 0x00, 0x01, 0x14, 0x02, 0x00];

/// The CustomDestinations ("pinned items") file that sits next to an
/// AutomaticDestinations file: same parent tree, `CustomDestinations`
/// directory component and a `.customDestinations-ms` name.
fn cust_sibling_path(auto_path: &Path) -> Option<PathBuf> {
    const SUFFIX: &str = ".automaticdestinations-ms";
    let dir = auto_path.parent()?;
    if !dir.file_name()?.eq_ignore_ascii_case("AutomaticDestinations") {
        return None;
    }
    let file = auto_path.file_name()?.to_string_lossy().into_owned();
    let lc = file.to_lowercase();
    if !lc.ends_with(SUFFIX) {
        return None;
    }
    let stem = &file[..file.len() - SUFFIX.len()];
    let mut out = match dir.parent() {
        Some(p) => p.to_path_buf(),
        None => return None,
    };
    out.push("CustomDestinations");
    out.push(format!("{stem}.customDestinations-ms"));
    Some(out)
}

/// Rename matching records inside the CustomDestinations twin of
/// `auto_path`. The file is not a CFB container: a fixed preamble followed
/// by raw LNK records concatenated back to back. Records are located by
/// scanning for the LNK header signature and the preamble is preserved
/// verbatim (renaming never changes the record count). Returns Ok(None)
/// when there is no cust file (the common case), otherwise Ok(Some(w)).
fn sync_custom_destinations(
    auto_path: &Path,
    renames: &[(String, String)],
    t: &i18n::Strings,
) -> Result<Option<Vec<String>>, String> {
    let Some(cust) = cust_sibling_path(auto_path) else {
        return Ok(None);
    };
    if !cust.exists() {
        return Ok(None);
    }
    let data = std::fs::read(&cust).map_err(|e| tr(t.cust_read_failed, &[&e]))?;
    let mut starts: Vec<usize> = Vec::new();
    let mut i = 0;
    while i + LNK_SIGNATURE.len() <= data.len() {
        if data[i..i + LNK_SIGNATURE.len()] == LNK_SIGNATURE {
            starts.push(i);
            i += LNK_SIGNATURE.len();
        } else {
            i += 1;
        }
    }
    if starts.is_empty() {
        return Ok(None);
    }
    let mut out: Vec<u8> = data[..starts[0]].to_vec();
    let mut changed = 0usize;
    let mut warnings: Vec<String> = Vec::new();
    for (ri, &start) in starts.iter().enumerate() {
        let end = starts.get(ri + 1).copied().unwrap_or(data.len());
        let rec = &data[start..end];
        let mut patched: Option<Vec<u8>> = None;
        if let Ok(target) = lnk::current_target(rec) {
            for (old_path, new_path) in renames {
                if target.eq_ignore_ascii_case(old_path) {
                    match lnk::rename_target(rec, &target, new_path) {
                        Ok((p, _)) => {
                            patched = Some(p);
                            break;
                        }
                        Err(e) => warnings.push(tr(t.cust_rename_failed, &[&target, &e])),
                    }
                }
            }
        }
        match patched {
            Some(p) => {
                changed += 1;
                out.extend_from_slice(&p);
            }
            None => out.extend_from_slice(rec),
        }
    }
    if changed == 0 {
        return Ok(Some(warnings));
    }
    make_backup(&cust, t.cust_backup_failed, t)?;
    std::fs::write(&cust, out).map_err(|e| tr(t.cust_write_failed, &[&e]))?;
    Ok(Some(warnings))
}

/// Remove the records whose LNK target matches one of the paths in
/// targets from the CustomDestinations twin of auto_path. Same file-shape
/// assumptions as sync_custom_destinations: the preamble is kept verbatim
/// and records are delimited by the LNK header signature. Returns Ok(None)
/// when there is no cust file, otherwise Ok(Some(removed_count)).
fn cust_remove_records(
    auto_path: &Path,
    targets: &[String],
    t: &i18n::Strings,
) -> Result<Option<usize>, String> {
    let Some(cust) = cust_sibling_path(auto_path) else {
        return Ok(None);
    };
    if !cust.exists() {
        return Ok(None);
    }
    let data = std::fs::read(&cust).map_err(|e| tr(t.cust_read_failed, &[&e]))?;
    let mut starts: Vec<usize> = Vec::new();
    let mut i = 0;
    while i + LNK_SIGNATURE.len() <= data.len() {
        if data[i..i + LNK_SIGNATURE.len()] == LNK_SIGNATURE {
            starts.push(i);
            i += LNK_SIGNATURE.len();
        } else {
            i += 1;
        }
    }
    if starts.is_empty() {
        return Ok(None);
    }
    let mut out: Vec<u8> = data[..starts[0]].to_vec();
    let mut removed = 0usize;
    for (ri, &start) in starts.iter().enumerate() {
        let end = starts.get(ri + 1).copied().unwrap_or(data.len());
        let rec = &data[start..end];
        let hit = match lnk::current_target(rec) {
            Ok(target) => targets.iter().any(|t| t.eq_ignore_ascii_case(&target)),
            Err(_) => false,
        };
        if hit {
            removed += 1;
        } else {
            out.extend_from_slice(rec);
        }
    }
    if removed == 0 {
        return Ok(Some(0));
    }
    make_backup(&cust, t.cust_backup_failed, t)?;
    std::fs::write(&cust, out).map_err(|e| tr(t.cust_write_failed, &[&e]))?;
    Ok(Some(removed))
}

/// Remove the entry at `idx` from the document, including its `.lnk`
/// stream (named after the entry number in hex). Returns the entry number.
fn remove_entry_and_stream(doc: &mut FileDoc, idx: usize) -> u32 {
    let num = doc.dest.remove(idx);
    let hex = format!("{num:x}");
    if let Some(pos) = doc
        .streams
        .iter()
        .position(|s| s.name.eq_ignore_ascii_case(&hex))
    {
        doc.streams.remove(pos);
        if doc.dest_idx > pos {
            doc.dest_idx -= 1;
        }
    }
    num
}


/// Existing backup files for a jump list file: every `<name>.*.bak`
/// snapshot created by earlier saves (legacy one-time `.bak` files
/// included), newest first by modification time.
fn backups_for(path: &Path) -> Vec<PathBuf> {
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let Some(fname) = path.file_name().map(|f| f.to_string_lossy().into_owned()) else {
        return Vec::new();
    };
    let prefix = format!("{fname}.");
    let mut out: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&prefix) || !name.ends_with(".bak") {
                continue;
            }
            let p = ent.path();
            if let Ok(mtime) = std::fs::metadata(&p).and_then(|m| m.modified()) {
                out.push((mtime, p));
            }
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, p)| p).collect()
}

/// "YYYY-MM-DD HH:MM:SS" of a file's modification time (menu labels).
fn backup_time_str(bak: &Path) -> String {
    match std::fs::metadata(bak).and_then(|m| m.modified()) {
        Ok(st) => chrono::DateTime::<chrono::Utc>::from(st)
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
        Err(_) => String::new(),
    }
}

/// Maximum number of backups kept per jump-list file; the oldest backup
/// is deleted when a save pushes the count past this limit.
const MAX_BACKUPS: usize = 50;

/// Copy `path` to a timestamped backup `<name>.<YYYY-MM-DD_HH-MM-SS>.bak`
/// next to it (a numeric suffix avoids same-second clashes) and prune the
/// oldest backups beyond [`MAX_BACKUPS`]. Called before every write so
/// each save leaves its own restore point.
fn make_backup(path: &Path, err_tpl: &str, t: &i18n::Strings) -> Result<PathBuf, String> {
    let stem = path.file_name().ok_or(t.no_file_name)?.to_os_string();
    let ts = chrono::Local::now().format("%Y-%m-%d_%H-MM-SS");
    let mut bak = {
        let mut cand = stem.clone();
        cand.push(format!(".{}.bak", ts));
        path.with_file_name(cand)
    };
    let mut n = 0u32;
    while bak.exists() {
        n += 1;
        let mut cand = stem.clone();
        cand.push(format!(".{}.{}.bak", ts, n));
        bak = path.with_file_name(cand);
    }
    std::fs::copy(path, &bak).map_err(|e| tr(err_tpl, &[&e]))?;
    let mut baks = backups_for(path);
    if baks.len() > MAX_BACKUPS {
        for old in baks.split_off(MAX_BACKUPS) {
            let _ = std::fs::remove_file(&old);
        }
    }
    Ok(bak)
}

/// Whether an existing backup of `path` already holds byte-identical
/// content, in which case snapshotting the current file again would
/// only add a duplicate. Unreadable files count as "no duplicate".
fn backup_matches_existing(path: &Path) -> bool {
    let Ok(cur) = std::fs::read(path) else {
        return false;
    };
    for bak in backups_for(path) {
        if let Ok(data) = std::fs::read(&bak) {
            if data == cur {
                return true;
            }
        }
    }
    false
}

// ---------------------------------------------------------------- GUI state

#[derive(Clone)]
struct EditDialog {
    idx: usize,
    num: u32,
    buf: String,
    /// Keyboard focus cycle position: 0 = path input, 1 = OK, 2 = Cancel.
    /// Tab / Shift+Tab move it; persisted so the highlight survives frames.
    focus: usize,
    /// Whether egui keyboard focus has been pushed to the focused control
    /// at least once. Focus is forced only on Tab moves and on the first
    /// frame; afterwards the control that actually holds egui focus drives
    /// the index, so mouse clicks move focus freely.
    focus_set: bool,
}

/// State of the batch path-replacement dialog: one (old, new) prefix rule per row.
#[derive(Clone)]
struct BatchDialog {
    rules: Vec<(String, String)>,
    /// Keyboard focus index into the visual Tab order: each rule row
    /// contributes 3 stops (old input, new input, delete button), followed
    /// by add-rule, OK and Cancel.
    focus: usize,
    /// Whether egui keyboard focus has been pushed to the focused control
    /// at least once. Focus is forced only on Tab moves and on the first
    /// frame; afterwards the control that actually holds egui focus drives
    /// the index, so mouse clicks move focus freely.
    focus_set: bool,
}

/// Right-click context menu over a program name in the app list: shows
/// the backup files of that program's jump-list file.
#[derive(Clone)]
struct BackupMenu {
    /// Jump-list file of the right-clicked program, captured when the
    /// menu opens; a rebuilt app list can never retarget this menu.
    path: PathBuf,
    /// Display name of the program, captured when the menu opens.
    display: String,
    pos: egui::Pos2,
    /// Backup entries computed once when the menu opens.
    items: Vec<BackupItem>,
}

/// One backup file row in the app-list menu.
#[derive(Clone)]
struct BackupItem {
    path: PathBuf,
    time: String,
    count: Option<usize>,
}

/// What the status bar is currently showing. The kind and the raw
/// arguments are stored instead of a formatted string, so the text is
/// re-rendered with the current language whenever it is displayed.
#[derive(Clone, Copy)]
enum StatusKind {
    Scanning,
    ScanDone,
    WorkerCrashed,
    LoadedApp,
    LoadedFile,
    OpenFailed,
    Refreshed,
    RefreshFailed,
    NoFileOpen,
    FileClosed,
    Saved,
    SaveFailed,
    PathChanged,
    EntryDeleted,
    EntriesDeleted,
    NoChecked,
    CheckedInvalid,
    NoInvalid,
    CheckingInvalid,
    BatchPathsFixed,
    BatchNoMatch,
    VolumeIdentitiesFixed,
    VolumeIdNoMismatch,
    LnkPathsFixed,
    LnkNoMismatch,
    ModifyFailed,
    BackupRestored,
    RestoreFailed,
    BackupDeleted,
    DelBackupFailed,
}

#[derive(Clone)]
struct StatusMsg {
    kind: StatusKind,
    args: Vec<String>,
    /// Extra text appended after the translated message (e.g. warnings
    /// produced while saving).
    suffix: Option<String>,
}

/// How long one path-check round may take before the results collected
/// so far are returned and the remaining rows stay blank.
const PATH_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Root probes get this long to answer; a root still silent after it is
/// treated as unreachable and its entries are marked invalid.
const ROOT_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// The root part of a Windows path: a drive root like `E:\` or a UNC
/// share root like `\\server\share\`. Empty for relative paths, which
/// are then checked on their own.
fn path_root(p: &str) -> String {
    let b = p.as_bytes();
    let sep = |i: usize| i < b.len() && (b[i] == b'\\' || b[i] == b'/');
    let mut idx;
    if sep(0) && sep(1) {
        // UNC-style: \\server\share
        idx = 2;
        let mut comps = 0;
        while comps < 2 {
            while sep(idx) {
                idx += 1;
            }
            let start = idx;
            while idx < b.len() && !sep(idx) && b[idx] != b':' {
                idx += 1;
            }
            if idx == start {
                break;
            }
            comps += 1;
        }
        if sep(idx) {
            idx += 1;
        }
    } else if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        // Drive-letter path: X:\ (or a bare X:)
        idx = 2;
        if sep(idx) {
            idx += 1;
        }
    } else {
        return String::new();
    }
    let end = idx.min(p.len());
    p[..end].to_string()
}

// Shell references like `knownfolder:{GUID}` point at a known folder
// (optionally followed by `\rest`); they must be resolved through the
// shell before their existence can be tested.
#[link(name = "shell32")]
unsafe extern "system" {
    fn SHGetKnownFolderPath(
        rfid: *const KnownGuid,
        dw_flags: u32,
        token: *mut std::ffi::c_void,
        psz_path: *mut *mut u16,
    ) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(ptr: *mut std::ffi::c_void);
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetVolumeInformationW(
        root_path_name: *const u16,
        volume_name_buffer: *mut u16,
        volume_name_size: u32,
        serial_number: *mut u32,
        max_component_length: *mut u32,
        file_system_flags: *mut u32,
        file_system_name_buffer: *mut u16,
        file_system_name_size: u32,
    ) -> i32;
}

/// The Windows GUID memory layout (Data1 u32, Data2 u16, Data3 u16,
/// Data4 8 bytes, big-endian on disk).
#[repr(C)]
struct KnownGuid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

fn is_knownfolder_ref(p: &str) -> bool {
    matches!(p.get(..12), Some(head) if head.eq_ignore_ascii_case("knownfolder:"))
}

/// True for URI-scheme references like `ms-photos:spareprocess-viewer`:
/// a scheme prefix before the first colon that is not a drive letter.
/// These are not filesystem paths, so they cannot be existence-checked
/// and are left unmarked by the invalid-path detection.
fn is_scheme_ref(p: &str) -> bool {
    if is_knownfolder_ref(p) {
        return false;
    }
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        // Drive-letter reference like `C:...` or a bare `C:`.
        return false;
    }
    for c in p.chars() {
        match c {
            ':' => return true,
            '\\' | '/' => return false,
            _ => {}
        }
    }
    false
}

/// True for shell namespace references like ::{CLSID}... , which the
/// Control Panel jump list uses: IDList-based redirections rather than
/// filesystem paths.
fn is_shell_ref(p: &str) -> bool {
    let t = p.trim_start();
    t.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("::{"))
}

/// Display name for a shell namespace reference: every ::{CLSID}
/// segment is mapped to a friendly name (built-in table first, then
/// the localized CLSID name from the registry), and the numeric
/// IDList indices in between are dropped, so Control Panel entries
/// read like 控制面板\\设备管理器.
fn shell_ref_display(p: &str, lang: i18n::Lang) -> Option<String> {
    if !is_shell_ref(p) {
        return None;
    }
    let t = p.trim_start();
    let mut parts: Vec<String> = Vec::new();
    for (i, seg) in t.split('\\').enumerate() {
        if seg.is_empty() {
            continue;
        }
        if i > 0 && seg.bytes().all(|b| b.is_ascii_digit()) {
            // Numeric IDList index inside the parent shell folder.
            continue;
        }
        if seg.len() > 4 && seg.get(..3) == Some("::{") && seg.ends_with('}') {
            let guid = &seg[3..seg.len() - 1];
            parts.push(shell_guid_name(guid, lang));
        } else if i == 0 {
            return None;
        } else {
            parts.push(seg.to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\\"))
    }
}

/// Friendly name for one CLSID: built-in zh/en table first, then the
/// localized name from the registry, finally Shell{CLSID}.
fn shell_guid_name(guid: &str, lang: i18n::Lang) -> String {
    const TABLE: &[(&str, &str, &str)] = &[
        ("20D04FE0-3AEA-1069-A2D8-08002B30309D", "此电脑", "This PC"),
        ("645FF040-5081-101B-9F08-00AA002F954E", "回收站", "Recycle Bin"),
        ("B4BFCC3A-DB2C-424C-B029-7FE99A87C641", "桌面", "Desktop"),
        ("26EE0668-A00A-44D7-9371-BEB064C98683", "控制面板", "Control Panel"),
        ("A8A91A66-3A7D-4424-8D24-04E180695C7A", "设备和打印机", "Devices and Printers"),
        ("7007ACC7-3202-11D1-AAD2-00805FC12710", "网络和共享中心", "Network and Sharing Center"),
        ("F02C1A0D-BE21-4350-88B7-90FC733F17CE", "网络", "Network"),
    ];
    for (g, zh, en) in TABLE {
        if guid.eq_ignore_ascii_case(g) {
            return if lang == i18n::Lang::Zh { (*zh).to_string() } else { (*en).to_string() };
        }
    }
    if let Some(name) = resolve_clsid_name(guid) {
        return name;
    }
    format!("Shell{{{guid}}}")
}

static CLSID_NAME_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Option<String>>>> =
    std::sync::OnceLock::new();

fn clsid_name_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, Option<String>>> {
    CLSID_NAME_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Localized display name of a CLSID read from HKCR\\CLSID\\{guid}:
/// LocalizedString (typically an @dll,-resource indirect string, resolved
/// via SHLoadIndirectString) falling back to the key default (plain) value.
/// Cached for the process lifetime.
fn resolve_clsid_name(guid: &str) -> Option<String> {
    if let Some(hit) = clsid_name_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(guid)
    {
        return hit.clone();
    }
    let result = apps::clsid_display_name(guid);
    clsid_name_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(guid.to_string(), result.clone());
    result
}

/// Parse the `{8-4-4-4-12}` GUID at the start of a knownfolder path.
fn parse_knownfolder_guid(s: &str) -> Option<KnownGuid> {
    let b = s.as_bytes();
    match s.get(..12) {
        Some(h) if h.eq_ignore_ascii_case("knownfolder:") => {}
        _ => return None,
    }
    if b.len() < 50 || b[12] != b'{' || b[49] != b'}' {
        return None;
    }
    let g = &s[13..49];
    let hx = |r: std::ops::Range<usize>| u64::from_str_radix(&g[r], 16).ok();
    let d1 = hx(0..8)? as u32;
    let d2 = hx(9..13)? as u16;
    let d3 = hx(14..18)? as u16;
    // Data4 is 8 bytes: the 4-digit group contributes 2 bytes, the
    // 12-digit group contributes the low 6 bytes of its u64 value.
    let hi = hx(19..23)? as u16;
    let lo = hx(24..36)?;
    let mut data4 = [0u8; 8];
    data4[..2].copy_from_slice(&hi.to_be_bytes());
    data4[2..].copy_from_slice(&lo.to_be_bytes()[2..]);
    Some(KnownGuid {
        data1: d1,
        data2: d2,
        data3: d3,
        data4,
    })
}

/// Resolve `knownfolder:{GUID}[\rest]` to a real filesystem path via
/// SHGetKnownFolderPath. None when the reference is malformed or the
/// folder cannot be resolved on this machine.
fn resolve_knownfolder(p: &str) -> Option<String> {
    let guid = parse_knownfolder_guid(p)?;
    let mut raw: *mut u16 = std::ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(&guid, 0, std::ptr::null_mut(), &mut raw) };
    if hr != 0 || raw.is_null() {
        return None;
    }
    // The result is a NUL-terminated UTF-16 string; reading it as a C
    // string would stop at the high zero byte of the first ASCII char.
    let folder = unsafe {
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(raw, len))
    };
    unsafe { CoTaskMemFree(raw.cast::<std::ffi::c_void>()) };
    let rest = p.get(50..).unwrap_or("");
    let rest = rest.trim_start_matches(['\\', '/']);
    if rest.is_empty() {
        return Some(folder);
    }
    Some(
        std::path::Path::new(&folder)
            .join(rest)
            .to_string_lossy()
            .into_owned(),
    )
}

/// Existence test for a jump-list entry path: knownfolder references
/// are resolved through the shell first, plain paths are tested as-is.
fn entry_path_exists(p: &str) -> bool {
    if is_knownfolder_ref(p) {
        resolve_knownfolder(p).is_some_and(|full| Path::new(&full).exists())
    } else {
        Path::new(p).exists()
    }
}

/// True for opaque 16-hex-digit identifiers some apps (e.g. the Remote
/// Desktop client) store in place of file paths. They are not filesystem
/// paths: the invalid-path detection skips them, and their taskbar
/// display name lives in a companion stream inside the same file.
fn is_opaque_id(p: &str) -> bool {
    let v = p.trim();
    v.len() == 16 && v.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Display name for an opaque entry: the DestList fixed data carries the
/// destination id as a u64 at offset 88, and the shell keeps the entry's
/// icon plus display name in a CFB stream named after that id in
/// lowercase hex. After the bitmap blob the stream holds length-prefixed
/// UTF-16 records; the first printable run is the name shown in the
/// taskbar jump list. Purely a display aid; nothing here is written back.
fn opaque_display(doc: &FileDoc, e: &destlist::Entry) -> Option<String> {
    if !is_opaque_id(&e.path) || e.fixed.len() < 96 {
        return None;
    }
    let id = u64::from_le_bytes(e.fixed[88..96].try_into().ok()?);
    let name = format!("{id:x}");
    let stream = doc
        .streams
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(&name))?;
    let b = &stream.data;
    let mut i = 0;
    while i + 1 < b.len() {
        let w = u16::from_le_bytes([b[i], b[i + 1]]);
        if !(0x20..0x7F).contains(&w) {
            i += 2;
            continue;
        }
        let start = i;
        while i + 1 < b.len() {
            let w2 = u16::from_le_bytes([b[i], b[i + 1]]);
            if !(0x20..0x7F).contains(&w2) {
                break;
            }
            i += 2;
        }
        if (i - start) / 2 >= 4 {
            return Some(
                b[start..i]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]) as u8 as char)
                    .collect(),
            );
        }
    }
    None
}

/// Check which entry paths no longer exist on disk, in parallel, with
/// two layers of protection against slow (e.g. unreachable network)
/// paths:
/// 1. Root pre-check: every distinct path root is probed once,
///    concurrently. Paths under a root that does not exist are invalid
///    without touching each entry; a root that does not answer within
///    `ROOT_PROBE_TIMEOUT` is treated as unreachable and its entries
///    are marked invalid too.
/// 2. Overall deadline: whatever is confirmed within
///    `PATH_CHECK_TIMEOUT` is returned; entries whose check never
///    finished stay unconfirmed.
/// The number of per-entry worker threads is roughly one per 100
/// entries. Returns the sorted indices of the confirmed-missing paths.
fn find_invalid_paths(paths: &[String]) -> Vec<usize> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    let n = paths.len();
    if n == 0 {
        return Vec::new();
    }
    let start = std::time::Instant::now();
    let mut bad: Vec<usize> = Vec::new();

    // Group entries by their path root so each root is probed only once.
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    let mut loose: Vec<usize> = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        if is_shell_ref(p) {
            // ::{CLSID}... shell namespace refs are IDList-based, not
            // paths; skip the existence check entirely.
            continue;
        }
        let root = path_root(p);
        if root.is_empty() {
            // Scheme references (e.g. `ms-photos:...`) and opaque ids
            // are not paths; skip them, everything else is checked
            // per entry.
            if !is_scheme_ref(p) && !is_opaque_id(p) {
                loose.push(i);
            }
        } else {
            groups.entry(root).or_default().push(i);
        }
    }

    // Phase 1: probe every root concurrently. The probes run in
    // detached threads so a hung probe cannot block us past the
    // timeout.
    let alive: Arc<Mutex<HashMap<String, bool>>> = Arc::new(Mutex::new(HashMap::new()));
    for root in groups.keys() {
        let alive = alive.clone();
        let root = root.clone();
        std::thread::spawn(move || {
            let ok = Path::new(root.as_str()).exists();
            if let Ok(mut m) = alive.lock() {
                m.insert(root, ok);
            }
        });
    }
    let root_count = groups.len();
    let probe_start = std::time::Instant::now();
    while root_count > 0 && probe_start.elapsed() < ROOT_PROBE_TIMEOUT {
        let got = alive.lock().map(|m| m.len()).unwrap_or(root_count);
        if got >= root_count {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let alive = alive.lock().map(|m| m.clone()).unwrap_or_default();

    // Classify: dead roots invalidate their entries at once; living
    // roots (and rootless paths) still need per-entry checks; roots
    // that never answered stay unconfirmed (blank).
    let mut items: Vec<(usize, String)> = Vec::new();
    for (root, idxs) in &groups {
        match alive.get(root) {
            Some(true) => {
                for i in idxs {
                    items.push((*i, paths[*i].clone()));
                }
            }
            Some(false) => bad.extend(idxs.iter().copied()),
            // Silent past the probe window: treat as unreachable.
            None => bad.extend(idxs.iter().copied()),
        }
    }
    for i in loose {
        items.push((i, paths[i].clone()));
    }

    // Phase 2: parallel per-entry checks, again bounded by the shared
    // deadline so a few stragglers cannot hold up the UI.
    if !items.is_empty() {
        use std::sync::mpsc;
        let (tx, rx) = mpsc::channel::<Vec<usize>>();
        let threads = (n / 100).max(1);
        let chunk = items.len().div_ceil(threads);
        let mut pending = 0usize;
        for part in items.chunks(chunk) {
            let tx = tx.clone();
            let part = part.to_vec();
            std::thread::spawn(move || {
                let mut local = Vec::new();
                for (i, p) in &part {
                    if !entry_path_exists(p) {
                        local.push(*i);
                    }
                }
                let _ = tx.send(local);
            });
            pending += 1;
        }
        drop(tx);
        while pending > 0 {
            match rx.recv_timeout(std::time::Duration::from_millis(20)) {
                Ok(local) => {
                    bad.extend(local);
                    pending -= 1;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if start.elapsed() >= PATH_CHECK_TIMEOUT {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    bad.sort_unstable();
    bad
}

/// Drive root "E:" of a Windows path; None for UNC paths, scheme
/// references and opaque ids.
fn drive_root(p: &str) -> Option<&str> {
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        Some(&p[..2])
    } else {
        None
    }
}

/// The volume serial number of a drive root like "E:", queried with
/// GetVolumeInformationW. None when the drive does not exist.
fn drive_serial(root: &str) -> Option<u32> {
    let mut units: Vec<u16> = root.encode_utf16().collect();
    units.push(0x5c); // trailing backslash
    units.push(0);
    let mut serial = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            units.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok != 0 {
        Some(serial)
    } else {
        None
    }
}

/// Row indices whose numbered .lnk stream records a different volume
/// than the DestList path's drive. The shell opens such an entry
/// through the link's volume identity, so clicking it in the taskbar
/// menu reports the item as unavailable; the rows are greyed out in
/// the table as a warning.
fn find_volume_mismatches(
    streams: &[(String, Vec<u8>)],
    nums: &[u32],
    paths: &[String],
) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, (num, path)) in nums.iter().zip(paths).enumerate() {
        if is_scheme_ref(path) || is_opaque_id(path) || is_knownfolder_ref(path) {
            continue;
        }
        let name = format!("{num:x}");
        let Some((_, data)) = streams.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)) else {
            continue;
        };
        let Some(link_serial) = lnk::link_volume_serial(data) else {
            continue;
        };
        if link_serial == 0 {
            continue;
        }
        let Some(root) = drive_root(path) else {
            continue;
        };
        let Some(drive) = drive_serial(root) else {
            continue;
        };
        if drive != 0 && drive != link_serial {
            out.push(i);
        }
    }
    out
}

/// Row indices whose DestList path is a plain absolute drive-letter or UNC
/// path that still exists on disk, but whose numbered .lnk stream targets a
/// different path. Candidates for the batch "fix LNK paths" repair.
fn find_lnk_target_mismatches(
    streams: &[(String, Vec<u8>)],
    nums: &[u32],
    paths: &[String],
) -> Vec<usize> {
    let mut out = Vec::new();
    for (i, (num, path)) in nums.iter().zip(paths).enumerate() {
        if is_scheme_ref(path) || is_opaque_id(path) || is_knownfolder_ref(path) {
            continue;
        }
        if drive_root(path).is_none() && !path.starts_with("\\\\") {
            continue;
        }
        if !Path::new(path).exists() {
            continue;
        }
        let name = format!("{num:x}");
        let Some((_, data)) = streams.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)) else {
            continue;
        };
        let Ok(target) = lnk::current_target(data) else {
            continue;
        };
        if !target.eq_ignore_ascii_case(path) {
            out.push(i);
        }
    }
    out
}

impl StatusMsg {
    fn new(kind: StatusKind) -> Self {
        StatusMsg {
            kind,
            args: Vec::new(),
            suffix: None,
        }
    }

    fn text(&self, t: &i18n::Strings, lang: i18n::Lang) -> String {
        let args: Vec<&dyn std::fmt::Display> = self
            .args
            .iter()
            .map(|a| a as &dyn std::fmt::Display)
            .collect();
        let base = match self.kind {
            StatusKind::Scanning => t.scanning.to_owned(),
            StatusKind::ScanDone => tr(t.scan_done, &args),
            StatusKind::WorkerCrashed => t.worker_crashed.to_owned(),
            StatusKind::LoadedApp => tr(t.loaded_app, &args),
            StatusKind::LoadedFile => tr(t.loaded_file, &args),
            StatusKind::OpenFailed => tr(t.open_failed, &args),
            StatusKind::Refreshed => tr(t.refreshed, &args),
            StatusKind::RefreshFailed => tr(t.refresh_failed, &args),
            StatusKind::NoFileOpen => t.no_file_open.to_owned(),
            StatusKind::FileClosed => t.file_closed.to_owned(),
            StatusKind::Saved => tr(t.saved, &args),
            StatusKind::SaveFailed => tr(t.save_failed, &args),
            StatusKind::PathChanged => t.path_changed.to_owned(),
            StatusKind::EntryDeleted => tr(t.entry_deleted, &args),
            StatusKind::EntriesDeleted => tr(t.entries_deleted, &args),
            StatusKind::NoChecked => t.no_checked.to_owned(),
            StatusKind::CheckedInvalid => tr(t.checked_invalid, &args),
            StatusKind::NoInvalid => t.no_invalid.to_owned(),
            StatusKind::CheckingInvalid => t.checking_invalid.to_owned(),
            StatusKind::BatchPathsFixed => tr(t.batch_paths_fixed, &args),
            StatusKind::BatchNoMatch => t.batch_no_match.to_owned(),
            StatusKind::VolumeIdentitiesFixed => tr(t.volume_identities_fixed, &args),
            StatusKind::VolumeIdNoMismatch => t.volume_id_no_mismatch.to_owned(),
            StatusKind::LnkPathsFixed => tr(t.lnk_paths_fixed, &args),
            StatusKind::LnkNoMismatch => t.lnk_no_mismatch.to_owned(),
            StatusKind::ModifyFailed => tr(t.modify_failed, &args),
            StatusKind::BackupRestored => tr(t.backup_restored, &args),
            StatusKind::RestoreFailed => tr(t.restore_failed, &args),
            StatusKind::BackupDeleted => tr(t.backup_deleted, &args),
            StatusKind::DelBackupFailed => tr(t.del_backup_failed, &args),
        };
        match &self.suffix {
            Some(s) => {
                let sep = if lang == i18n::Lang::Zh { "；" } else { "; " };
                format!("{base}{sep}{s}")
            }
            None => base,
        }
    }
}

struct App {
    rx: mpsc::Receiver<WorkerMsg>,
    /// Sender kept so short-lived helper threads can report back.
    tx: mpsc::Sender<WorkerMsg>,
    apps: Vec<apps::AppEntry>,
    apps_loading: bool,
    /// True while the background invalid-path check is running.
    checking_invalid: bool,
    /// True while an automatic validity check (the 有效 column) is running.
    validity_pending: bool,
    /// Row indices whose target path no longer exists (table's last column).
    invalid_rows: HashSet<usize>,
    /// Row indices whose .lnk stream records a different volume than the
    /// DestList path's drive; painted grey as a click-will-fail warning.
    mismatch_rows: HashSet<usize>,
    /// Row indices whose DestList path is a valid drive/UNC path but whose
    /// .lnk stream targets a different path; batch LNK-fix candidates.
    lnk_fix_rows: HashSet<usize>,
    /// Bumped per validity-check request; stale results are ignored.
    validity_gen: u64,
    /// Index of the program picked in the left list; None until the user clicks one.
    selected_app: Option<usize>,
    file: Option<FileDoc>,
    selected_item: Option<usize>,
    /// Row indices ticked in the entry table, for batch delete.
    item_checked: HashSet<usize>,
    filter: String,
    /// Live filter for the center entry table (matches cell text).
    item_filter: String,
    status: Option<StatusMsg>,
    edit: Option<EditDialog>,
    /// Batch path-replacement dialog state; None when closed.
    batch: Option<BatchDialog>,
    /// Right-click context menu over a program name in the app list.
    backup_menu: Option<BackupMenu>,
    /// Dialog session counter: bumped each time a dialog opens so its text
    /// inputs get fresh egui widget state (cursor defaults to end of text
    /// instead of restoring a stale position from the previous session).
    dlg_seq: u64,
    /// Index of the column boundary currently being dragged to resize
    /// (the column to the left of the boundary); None when idle.
    resizing_col: Option<usize>,
    /// Last persisted window rect [outer_x, outer_y, inner_w, inner_h].
    last_win_rect: Option<[f32; 4]>,
    fonts_loaded: bool,
    // --- new in the menu/toolbar/i18n revision ---
    settings: settings::Settings,
    t: i18n::Strings,
    /// True when the open document has in-memory changes not yet written.
    dirty: bool,
}

impl App {
    fn new() -> Self {
        let (msg_tx, msg_rx) = mpsc::channel();
        let app_tx = msg_tx.clone();
        let settings = settings::load();
        let t = i18n::Strings::new(settings.lang);
        std::thread::spawn(move || worker_main(msg_tx, t));
        App {
            rx: msg_rx,
            tx: app_tx,
            apps: Vec::new(),
            apps_loading: true,
            checking_invalid: false,
            validity_pending: false,
            invalid_rows: HashSet::new(),
            mismatch_rows: HashSet::new(),
            lnk_fix_rows: HashSet::new(),
            validity_gen: 0,
            selected_app: None,
            file: None,
            selected_item: None,
            item_checked: HashSet::new(),
            filter: String::new(),
            item_filter: String::new(),
            status: Some(StatusMsg::new(StatusKind::Scanning)),
            edit: None,
            batch: None,
            backup_menu: None,
            dlg_seq: 0,
        resizing_col: None,
        last_win_rect: None,
            fonts_loaded: false,
            settings,
            t,
            dirty: false,
        }
    }

    // ------------------------------------------------------------ settings

    fn set_theme(&mut self, pref: settings::ThemePref) {
        if self.settings.theme == pref {
            return;
        }
        self.settings.theme = pref;
        settings::save(&self.settings);
    }

    fn set_lang(&mut self, ctx: &egui::Context, lang: i18n::Lang) {
        if self.settings.lang == lang {
            return;
        }
        self.settings.lang = lang;
        self.t = i18n::Strings::new(lang);
        settings::save(&self.settings);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(self.t.app_title.to_owned()));
    }

    /// Apply the theme preference. The stock egui visuals of the resolved
    /// theme are used as-is; "system" is resolved by egui itself from the
    /// OS theme reported by the window backend.
    fn apply_theme(&mut self, ctx: &egui::Context) {
        ctx.set_theme(match self.settings.theme {
            settings::ThemePref::Light => egui::ThemePreference::Light,
            settings::ThemePref::Dark => egui::ThemePreference::Dark,
            settings::ThemePref::System => egui::ThemePreference::System,
        });
    }

    // ------------------------------------------------------------ file actions

    fn select_app(&mut self, i: usize) {
        if i >= self.apps.len() {
            return;
        }
        self.selected_app = Some(i);
        self.selected_item = None;
        self.item_checked.clear();
        let (path, display) = {
            let a = &self.apps[i];
            (a.path.clone(), a.display.clone())
        };
        match load_file_doc(&path, display.clone(), &self.t) {
            Ok(doc) => {
                let n = doc.dest.entries.len();
                self.file = Some(doc);
                self.dirty = false;
                self.sync_app_count();
                self.schedule_validity_check();
                self.status = Some(StatusMsg {
                    kind: StatusKind::LoadedApp,
                    args: vec![display, n.to_string()],
                    suffix: None,
                });
            }
            Err(e) => self.status = Some(StatusMsg {
                kind: StatusKind::OpenFailed,
                args: vec![e],
                suffix: None,
            }),
        }
    }

    fn refresh(&mut self) {
        let Some(sel) = self.selected_app else {
            return;
        };
        let Some(app) = self.apps.get(sel) else {
            return;
        };
        let path = app.path.clone();
        let display = app.display.clone();
        match load_file_doc(&path, display.clone(), &self.t) {
            Ok(doc) => {
                let n = doc.dest.entries.len();
                self.file = Some(doc);
                self.selected_item = None;
                self.dirty = false;
                self.sync_app_count();
                self.item_checked.clear();
                self.schedule_validity_check();
                self.status = Some(StatusMsg {
                    kind: StatusKind::Refreshed,
                    args: vec![display, n.to_string()],
                    suffix: None,
                });
            }
            Err(e) => self.status = Some(StatusMsg {
                kind: StatusKind::RefreshFailed,
                args: vec![e],
                suffix: None,
            }),
        }
    }

    /// Keep the left-list entry count of the selected app in sync with the
    /// loaded document, so deletions/refreshes update "Program (N)" right away.
    fn sync_app_count(&mut self) {
        let len = match self.file.as_ref() {
            Some(d) => d.dest.entries.len(),
            None => return,
        };
        if let Some(sel) = self.selected_app {
            if let Some(app) = self.apps.get_mut(sel) {
                app.count = Some(len);
            }
        }
    }

    fn open_file(&mut self) {
        if !self.confirm_unsaved() {
            return;
        }
        let t = self.t;
        let pick = rfd::FileDialog::new()
            .set_title(t.dlg_open_title)
            .add_filter(t.dlg_filter_ms, &["ms"])
            .add_filter(t.dlg_filter_all, &["*"])
            .pick_file();
        let Some(path) = pick else { return };
        let fname = path
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();
        match load_file_doc(&path, fname.clone(), &t) {
            Ok(doc) => {
                let n = doc.dest.entries.len();
                self.status = Some(StatusMsg {
                    kind: StatusKind::LoadedFile,
                    args: vec![fname, n.to_string()],
                    suffix: None,
                });
                self.file = Some(doc);
                self.selected_item = None;
                self.dirty = false;
                self.item_checked.clear();
                self.schedule_validity_check();
            }
            Err(e) => self.status = Some(StatusMsg {
                kind: StatusKind::OpenFailed,
                args: vec![e],
                suffix: None,
            }),
        }
    }

    fn do_save(&mut self) {
        let t = self.t;
        if self.file.is_none() {
            self.status = Some(StatusMsg::new(StatusKind::NoFileOpen));
            return;
        }
        // "Save File" is the only path that writes to disk: it commits the
        // staged changes in place (timestamped .bak backup on every save).
        let outcome = self.file.as_mut().map(|doc| save_doc(doc, &t));
        match outcome {
            Some(Ok((bak, warnings))) => {
                self.dirty = false;
                let sep = if self.settings.lang == i18n::Lang::Zh { "；" } else { "; " };
                self.status = Some(StatusMsg {
                    kind: StatusKind::Saved,
                    args: vec![bak.display().to_string()],
                    suffix: if warnings.is_empty() {
                        None
                    } else {
                        Some(warnings.join(sep))
                    },
                });
                if let Some(doc) = self.file.as_mut() {
                    doc.pending_renames.clear();
                    doc.pending_cust_deletes.clear();
                }
            }
            Some(Err(e)) => self.status = Some(StatusMsg {
                kind: StatusKind::SaveFailed,
                args: vec![e],
                suffix: None,
            }),
            None => {}
        }
    }

    /// Replace the program's jump list file with one of its
    /// backups (the menu's confirmation already passed). The current
    /// file is snapshotted first, so the restore itself is undoable.
    /// Reloads the editor when the restored file is the one open.
    fn restore_backup(&mut self, path: &Path, bak: &Path) {
        let display = self
            .apps
            .iter()
            .find(|a| a.path == path)
            .map(|a| a.display.clone())
            .unwrap_or_else(|| {
                path.file_name()
                    .map(|f| f.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        // Snapshot the current file first so the restore is undoable,
        // unless a byte-identical backup already exists.
        if !backup_matches_existing(path) {
            if let Err(e) = make_backup(path, self.t.backup_failed, &self.t) {
                self.status = Some(StatusMsg {
                    kind: StatusKind::RestoreFailed,
                    args: vec![e],
                    suffix: None,
                });
                return;
            }
        }
        if let Err(e) = std::fs::copy(bak, path) {
            self.status = Some(StatusMsg {
                kind: StatusKind::RestoreFailed,
                args: vec![e.to_string()],
                suffix: None,
            });
            return;
        }
        let open_here = self.file.as_ref().map(|d| d.path == path).unwrap_or(false);
        match load_file_doc(path, display, &self.t) {
            Ok(doc) => {
                let n = doc.dest.entries.len();
                if open_here {
                    self.file = Some(doc);
                    self.selected_item = None;
                    self.dirty = false;
                    self.item_checked.clear();
                    self.sync_app_count();
                }
                self.schedule_validity_check();
                self.status = Some(StatusMsg {
                    kind: StatusKind::BackupRestored,
                    args: vec![bak.display().to_string(), n.to_string()],
                    suffix: None,
                });
            }
            Err(e) => self.status = Some(StatusMsg {
                kind: StatusKind::RestoreFailed,
                args: vec![e],
                suffix: None,
            }),
        }
    }

    fn do_close_file(&mut self) {
        if self.file.is_none() {
            self.status = Some(StatusMsg::new(StatusKind::NoFileOpen));
            return;
        }
        if !self.confirm_unsaved() {
            return;
        }
        self.file = None;
        self.selected_item = None;
        self.edit = None;
        self.batch = None;
        self.item_checked.clear();
        self.invalid_rows.clear();
        self.mismatch_rows.clear();
        self.lnk_fix_rows.clear();
        self.validity_gen += 1;
        self.validity_pending = false;
        self.dirty = false;
        self.status = Some(StatusMsg::new(StatusKind::FileClosed));
    }

    /// If there are unsaved changes, ask. Returns true when the caller
    /// may proceed (saved, discarded, or nothing pending).
    fn confirm_unsaved(&mut self) -> bool {
        if !self.dirty {
            return true;
        }
        let t = self.t;
        let res = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(t.unsaved_title)
            .set_description(t.unsaved_desc)
            .set_buttons(rfd::MessageButtons::YesNoCancel)
            .show();
        match res {
            rfd::MessageDialogResult::Yes => {
                self.do_save();
                !self.dirty // proceed only when the save succeeded
            }
            rfd::MessageDialogResult::No => {
                self.dirty = false;
                true
            }
            _ => false, // Cancel
        }
    }

    fn do_exit(&mut self, ctx: &egui::Context) {
        if !self.confirm_unsaved() {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    // ------------------------------------------------------------ entry actions

    fn open_edit(&mut self) {
        self.dlg_seq += 1;
        let idx = match self.selected_item {
            Some(i) => i,
            None => return,
        };
        let info = self
            .file
            .as_ref()
            .and_then(|d| d.dest.entries.get(idx))
            .map(|e| {
                // Knownfolder entries are listed with their resolved path;
                // edit that value so the dialog matches the table.
                let buf = if is_knownfolder_ref(&e.path) {
                    resolve_knownfolder(&e.path).unwrap_or_else(|| e.path.clone())
                } else {
                    e.path.clone()
                };
                (buf, destlist::entry_number(&e.fixed))
            });
        if let Some((cur, num)) = info {
            self.edit = Some(EditDialog {
                idx,
                num,
                buf: cur,
                focus: 0,
                focus_set: false,
            });
        }
    }

    /// Apply a path edit to the in-memory DestList. The change is staged
    /// (marked unsaved); "Save File" is the only path that writes it to disk.
    fn confirm_edit(&mut self, new_path: String) {
        let t = self.t;
        let idx = match self.edit.as_ref() {
            Some(ed) => ed.idx,
            None => return,
        };
        self.edit = None;
        let outcome: Result<(), String> = match self.file.as_mut() {
            Some(doc) => {
                let old_path = doc.dest.entries[idx].path.clone();
                // The edit dialog shows a knownfolder entry's resolved path.
                // If the edited value still matches that resolution, keep the
                // original redirection-proof reference instead of writing a
                // plain path; a genuinely different target is saved as-is,
                // since plain paths are fully valid in DestList entries.
                let mut new_path = new_path;
                if is_knownfolder_ref(&old_path)
                    && resolve_knownfolder(&old_path)
                        .is_some_and(|resolved| new_path.eq_ignore_ascii_case(&resolved))
                {
                    new_path = old_path.clone();
                }
                if new_path.eq_ignore_ascii_case(&old_path) {
                    // Nothing actually changed; leave the entry untouched.
                    return;
                }
                let r = doc.dest.set_path(idx, &new_path, &t);
                if r.is_ok() {
                    let num = destlist::entry_number(&doc.dest.entries[idx].fixed);
                    doc.pending_renames.retain(|&(n, _, _)| n != num);
                    doc.pending_renames.push((num, old_path, new_path.clone()));
                }
                r
            }
            None => return,
        };
        if let Err(e) = outcome {
            self.status = Some(StatusMsg {
                kind: StatusKind::ModifyFailed,
                args: vec![e],
                suffix: None,
            });
            return;
        }
        // Stage the change; it is written to disk only when "Save File" is clicked.
        self.dirty = true;
        // The renamed entry's new path may or may not exist; recheck.
        self.schedule_validity_check();
        self.status = Some(StatusMsg::new(StatusKind::PathChanged));
    }

    /// Delete an entry from the in-memory DestList. Staged (marked unsaved);
    /// "Save File" is the only path that writes it to disk.
    fn delete_selected(&mut self) {
        let t = self.t;
        let idx = match self.selected_item {
            Some(i) => i,
            None => return,
        };
        let desc = match self.file.as_ref() {
            Some(d) => match d.dest.entries.get(idx) {
                Some(e) => e.path.clone(),
                None => return,
            },
            None => return,
        };
        let yes = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(t.dlg_delete_title)
            .set_description(tr(&t.dlg_delete_desc, &[&desc]))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
            == rfd::MessageDialogResult::Yes;
        if !yes {
            return;
        }
        self.selected_item = None;
        self.item_checked.clear();
        let num = match self.file.as_mut() {
            Some(doc) => {
                let old_path = doc.dest.entries.get(idx).map(|e| e.path.clone());
                let num = remove_entry_and_stream(doc, idx);
                // The pinned-items record still points at the on-disk path;
                // when this entry had a staged rename, the pre-rename path
                // is the one its record matches.
                let cust_target = match doc
                    .pending_renames
                    .iter()
                    .position(|(n, _, _)| *n == num)
                {
                    Some(pos) => {
                        let (_, old, _) = doc.pending_renames.remove(pos);
                        old
                    }
                    None => old_path.unwrap_or_default(),
                };
                if !cust_target.is_empty() {
                    doc.pending_cust_deletes.push(cust_target);
                }
                num
            }
            None => return,
        };
        // Stage the deletion; it is written to disk only when "Save File" is clicked.
        self.dirty = true;
        self.sync_app_count();
        self.schedule_validity_check();
        self.status = Some(StatusMsg {
            kind: StatusKind::EntryDeleted,
            args: vec![num.to_string()],
            suffix: None,
        });
    }


    /// Delete every ticked entry at once (checkbox column in the table).
    /// All deletions are staged in memory, like delete_selected; "Save File"
    /// is the only path that writes them to disk.
    fn delete_checked(&mut self) {
        let t = self.t;
        let mut idxs: Vec<usize> = self.item_checked.iter().copied().collect();
        if idxs.is_empty() {
            self.status = Some(StatusMsg::new(StatusKind::NoChecked));
            return;
        }
        idxs.sort_unstable();
        let n = idxs.len();
        let yes = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(t.dlg_delete_title)
            .set_description(tr(&t.dlg_delete_checked_desc, &[&n]))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show()
            == rfd::MessageDialogResult::Yes;
        if !yes {
            return;
        }
        // Staged delete: same bookkeeping as delete_selected, per entry.
        match self.file.as_mut() {
            Some(doc) => {
                for &idx in idxs.iter().rev() {
                    let old_path = doc.dest.entries.get(idx).map(|e| e.path.clone());
                    let num = remove_entry_and_stream(doc, idx);
                    let cust_target = match doc
                        .pending_renames
                        .iter()
                        .position(|(nn, _, _)| *nn == num)
                    {
                        Some(pos) => {
                            let (_, old, _) = doc.pending_renames.remove(pos);
                            old
                        }
                        None => old_path.unwrap_or_default(),
                    };
                    if !cust_target.is_empty() {
                        doc.pending_cust_deletes.push(cust_target);
                    }
                }
            }
            None => return,
        }
        self.selected_item = None;
        self.item_checked.clear();
        self.dirty = true;
        self.sync_app_count();
        self.schedule_validity_check();
        self.status = Some(StatusMsg {
            kind: StatusKind::EntriesDeleted,
            args: vec![n.to_string()],
            suffix: None,
        });
    }

    /// Ask a background thread to mark the entries whose target paths no
    /// longer exist; results fill `invalid_rows`, shown as "x" in the
    /// table's last column. Each request bumps the generation counter so
    /// stale results are ignored. Purely display side: nothing here is
    /// ever written back into the .ms file.
    fn schedule_validity_check(&mut self) {
        let Some(doc) = self.file.as_ref() else {
            return;
        };
        let paths: Vec<String> = doc
            .dest
            .entries
            .iter()
            .map(|e| e.path.clone())
            .collect();
        // Snapshot of the streams plus entry numbers, so the background
        // thread can also detect volume mismatches between a DestList
        // path and its .lnk stream.
        let streams: Vec<(String, Vec<u8>)> = doc
            .streams
            .iter()
            .map(|s| (s.name.clone(), s.data.clone()))
            .collect();
        let nums: Vec<u32> = doc
            .dest
            .entries
            .iter()
            .map(|e| destlist::entry_number(&e.fixed))
            .collect();
        // The column stays blank until this check confirms which rows
        // are invalid, and the button shows the checking state too.
        self.invalid_rows.clear();
        self.mismatch_rows.clear();
        self.lnk_fix_rows.clear();
        self.validity_pending = true;
        self.validity_gen += 1;
        let gen_id = self.validity_gen;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let bad = find_invalid_paths(&paths);
            let mismatched = find_volume_mismatches(&streams, &nums, &paths);
            let lnk_bad = find_lnk_target_mismatches(&streams, &nums, &paths);
            let _ = tx.send(WorkerMsg::Validity(gen_id, bad, mismatched, lnk_bad));
        });
    }

    /// Tick every entry whose target path no longer exists on disk. The
    /// existence check runs on a background thread so large lists (1000+
    /// entries) never freeze the UI; the result arrives as a worker message.
    fn select_invalid_items(&mut self) {
        let Some(doc) = self.file.as_ref() else {
            self.status = Some(StatusMsg::new(StatusKind::NoFileOpen));
            return;
        };
        if self.checking_invalid {
            return;
        }
        let paths: Vec<String> = doc.dest.entries.iter().map(|e| e.path.clone()).collect();
        let path = doc.path.clone();
        self.checking_invalid = true;
        self.status = Some(StatusMsg::new(StatusKind::CheckingInvalid));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let idxs = find_invalid_paths(&paths);
            let _ = tx.send(WorkerMsg::Invalid(path, idxs));
        });
    }

    /// Open the batch path-replacement dialog, pre-filled with a suggested
    /// old prefix derived from the paths currently marked invalid.
    fn open_batch_fix(&mut self) {
        self.dlg_seq += 1;
        let suggestion = match self.file.as_ref() {
            Some(doc) => {
                let invalid: Vec<String> = doc
                    .dest
                    .entries
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| self.invalid_rows.contains(i))
                    .map(|(_, e)| e.path.clone())
                    .collect();
                common_dir_prefix(&invalid)
            }
            None => String::new(),
        };
        self.batch = Some(BatchDialog {
            rules: vec![(suggestion, String::new())],
            focus: 0,
            focus_set: false,
        });
    }

    /// Apply prefix-replacement rules to the in-memory DestList. Like
    /// single edits the changes are staged; "Save File" writes them out.
    fn apply_batch_rules(&mut self, rules: Vec<(String, String)>) {
        let usable: Vec<(String, String)> = rules
            .into_iter()
            .filter(|(o, _)| !o.trim().is_empty())
            .collect();
        if usable.is_empty() {
            return;
        }
        let t = self.t;
        let mut changed = 0usize;
        let mut failed: Option<String> = None;
        if let Some(doc) = self.file.as_mut() {
            let n = doc.dest.entries.len();
            for idx in 0..n {
                let old_path = doc.dest.entries[idx].path.clone();
                for (old, new) in &usable {
                    let Some(new_path) = replace_ci(&old_path, old, new) else {
                        continue;
                    };
                    match doc.dest.set_path(idx, &new_path, &t) {
                        Ok(()) => {
                            let num = destlist::entry_number(&doc.dest.entries[idx].fixed);
                            doc.pending_renames.retain(|&(mn, _, _)| mn != num);
                            doc.pending_renames
                                .push((num, old_path.clone(), new_path.clone()));
                            changed += 1;
                        }
                        Err(e) => failed = Some(e),
                    }
                    break;
                }
                if failed.is_some() {
                    break;
                }
            }
        }
        if changed > 0 {
            self.dirty = true;
        }
        if let Some(e) = failed {
            self.status = Some(StatusMsg {
                kind: StatusKind::ModifyFailed,
                args: vec![e],
                suffix: None,
            });
            return;
        }
        if changed == 0 {
            self.status = Some(StatusMsg::new(StatusKind::BatchNoMatch));
            return;
        }
        self.item_checked.clear();
        self.schedule_validity_check();
        self.status = Some(StatusMsg {
            kind: StatusKind::BatchPathsFixed,
            args: vec![changed.to_string()],
            suffix: None,
        });
    }

    /// Batch repair of stale volume identities: for every entry whose
    /// .lnk stream records a different volume than the DestList path's
    /// drive (the grey rows), rewrite the stream's volume identity - the
    /// IDList volume item letter and the VolumeID drive type/serial - to
    /// the drive's current identity. Changes stay in memory until the
    /// user saves.
    fn fix_volume_identities(&mut self) {
        let Some(doc) = self.file.as_mut() else {
            return;
        };
        let streams: Vec<(String, Vec<u8>)> = doc
            .streams
            .iter()
            .map(|s| (s.name.clone(), s.data.clone()))
            .collect();
        let nums: Vec<u32> = doc
            .dest
            .entries
            .iter()
            .map(|e| destlist::entry_number(&e.fixed))
            .collect();
        let paths: Vec<String> = doc.dest.entries.iter().map(|e| e.path.clone()).collect();
        let mismatched = find_volume_mismatches(&streams, &nums, &paths);
        if mismatched.is_empty() {
            self.status = Some(StatusMsg::new(StatusKind::VolumeIdNoMismatch));
            return;
        }
        let mut fixed = 0usize;
        for i in &mismatched {
            let hex = format!("{:x}", nums[*i]);
            let Some(pos) = doc
                .streams
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case(&hex))
            else {
                continue;
            };
            if let Some(patched) = lnk::align_volume_identity(&doc.streams[pos].data, &paths[*i]) {
                doc.streams[pos].data = patched;
                fixed += 1;
            }
        }
        if fixed > 0 {
            self.dirty = true;
            self.schedule_validity_check();
        }
        self.status = Some(StatusMsg {
            kind: StatusKind::VolumeIdentitiesFixed,
            args: vec![fixed.to_string()],
            suffix: None,
        });
    }

    /// Sync the .lnk target of entries whose DestList path still exists but
    /// whose link points somewhere else. Only plain drive-letter and UNC
    /// DestList paths are eligible; scheme URLs, knownfolder references,
    /// opaque ids and relative paths are skipped. Streams are patched in
    /// memory; "Save File" writes them to disk.
    fn fix_lnk_paths(&mut self) {
        let t = self.t;
        let idxs: Vec<usize> = self.lnk_fix_rows.iter().copied().collect();
        let Some(doc) = self.file.as_mut() else {
            return;
        };
        let mut fixed = 0usize;
        let mut failed = 0usize;
        for i in idxs {
            let Some(entry) = doc.dest.entries.get(i) else {
                continue;
            };
            let path = entry.path.clone();
            if drive_root(&path).is_none() && !path.starts_with("\\\\") {
                continue;
            }
            if !entry_path_exists(&path) {
                continue;
            }
            let num = destlist::entry_number(&entry.fixed);
            let hex = format!("{num:x}");
            let Some(pos) = doc
                .streams
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case(&hex))
            else {
                failed += 1;
                continue;
            };
            let Ok(cur) = lnk::current_target(&doc.streams[pos].data) else {
                continue;
            };
            if cur.eq_ignore_ascii_case(&path) {
                continue;
            }
            match lnk::sync_stream_target(&doc.streams[pos].data, &path, &t) {
                Ok(Some(patched)) => {
                    doc.streams[pos].data = patched;
                    fixed += 1;
                }
                Ok(None) => {}
                Err(_) => failed += 1,
            }
        }
        if fixed > 0 {
            self.dirty = true;
            self.schedule_validity_check();
        }
        let fixed_s = fixed.to_string();
        let failed_s = failed.to_string();
        self.status = Some(if fixed == 0 && failed == 0 {
            StatusMsg::new(StatusKind::LnkNoMismatch)
        } else {
            StatusMsg {
                kind: StatusKind::LnkPathsFixed,
                args: vec![fixed_s],
                suffix: if failed > 0 {
                    Some(tr(t.lnk_fix_failed_suffix, &[&failed_s]))
                } else {
                    None
                },
            }
        });
    }

    // ------------------------------------------------------------ table painting

    fn draw_item_table(
        &mut self,
        ui: &mut egui::Ui,
        headers: [&str; 6],
        widths: [f32; 6],
        rows: &[(usize, [String; 6])],
    ) {
        let row_h = 24.0;
        let font_id = egui::TextStyle::Body.resolve(ui.style());
        let t = self.t;
        let selected_item = self.selected_item;

        // Header row: select-all checkbox + column titles. The titles also
        // act as resize handles: drag near a column boundary to widen or
        // narrow that column; explicit widths persist in settings.
        let all_on = !rows.is_empty() && rows.iter().all(|(i, _)| self.item_checked.contains(i));
        ui.horizontal(|ui| {
            let mut all = all_on;
            if ui.checkbox(&mut all, "").changed() {
                // Toggle only the visible (filtered) rows; hidden rows keep
                // their checked state so batch actions never touch them.
                for (i, _) in rows {
                    if all_on {
                        self.item_checked.remove(i);
                    } else {
                        self.item_checked.insert(*i);
                    }
                }
            }
            let (hresp, hpainter) = ui.allocate_painter(
                egui::vec2(ui.available_width(), row_h),
                egui::Sense::click_and_drag(),
            );
            let hrect = hresp.rect;
            let mut x = hrect.left() + 6.0;
            let mut bounds = [0.0f32; 6];
            for (ci, h) in headers.iter().enumerate() {
                hpainter.text(
                    egui::pos2(x, hrect.center().y),
                    egui::Align2::LEFT_CENTER,
                    *h,
                    font_id.clone(),
                    ui.visuals().text_color(),
                );
                x += widths[ci] + 12.0;
                bounds[ci] = x - 6.0; // middle of the gap after column ci
            }
            let ptr = hresp.interact_pointer_pos().or_else(|| hresp.hover_pos());
            let mut near_boundary = false;
            if let Some(ptr) = ptr {
                let mut best: Option<usize> = None;
                let mut best_d = f32::MAX;
                for (ci, &bx) in bounds.iter().enumerate() {
                    let d = (ptr.x - bx).abs();
                    if d <= 5.0 && d < best_d {
                        best = Some(ci);
                        best_d = d;
                    }
                }
                if hresp.drag_started() {
                    if let Some(ci) = best {
                        // Freeze the effective widths so the drag edits them.
                        if self.settings.col_widths.iter().any(|&w| w <= 0.0) {
                            self.settings.col_widths = widths;
                        }
                        self.resizing_col = Some(ci);
                    }
                }
                if let Some(ci) = self.resizing_col {
                    let delta = hresp.drag_delta();
                    if delta.x != 0.0 {
                        let w = (self.settings.col_widths[ci] + delta.x).clamp(24.0, 2000.0);
                        self.settings.col_widths[ci] = w;
                    }
                } else {
                    near_boundary = best.is_some();
                }
            }
            if hresp.drag_stopped() && self.resizing_col.take().is_some() {
                settings::save(&self.settings);
            }
            if near_boundary {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
        });
        ui.separator();

        let mut clicked = None;
        let mut dbl = None;
        let mut ctx_at = None;
        egui::ScrollArea::vertical().id_salt("items").show(ui, |ui| {
            for &(i, ref row) in rows.iter() {
                ui.horizontal(|ui| {
                    let mut on = self.item_checked.contains(&i);
                    if ui.checkbox(&mut on, "").changed() {
                        if on {
                            self.item_checked.insert(i);
                        } else {
                            self.item_checked.remove(&i);
                        }
                    }
                    let (resp, painter) = ui.allocate_painter(
                        egui::vec2(ui.available_width(), row_h),
                        egui::Sense::CLICK,
                    );
                    let rect = resp.rect;
                    let selected = selected_item == Some(i);
                    if selected {
                        painter.rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
                    } else if resp.hovered() {
                        painter.rect_filled(rect, 2.0, ui.visuals().faint_bg_color);
                    }
                    let muted = self.mismatch_rows.contains(&i);
                    let mut x = rect.left() + 6.0;
                    for (ci, cell) in row.iter().enumerate() {
                        let max_w = (widths[ci] - 4.0).max(8.0);
                        let text = truncate_est(cell, max_w, font_id.size);
                        let color = if cell == "x" {
                            // The validity column marks broken paths in red.
                            egui::Color32::from_rgb(225, 70, 70)
                        } else if muted {
                            // Grey: the .lnk volume identity disagrees
                            // with the path's drive.
                            ui.visuals().weak_text_color()
                        } else {
                            ui.visuals().text_color()
                        };
                        painter.text(
                            egui::pos2(x, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            text,
                            font_id.clone(),
                            color,
                        );
                        x += widths[ci] + 12.0;
                    }
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                    if resp.double_clicked() {
                        dbl = Some(i);
                    }
                    if resp.secondary_clicked() {
                        if let Some(p) = resp.interact_pointer_pos() {
                            let _ = p; // position handled by the built-in context menu
                            ctx_at = Some(i);
                        }
                    }
                    // Right-click menu: operates on the selected row (set below
                    // on secondary click, so it is already `i` when the menu
                    // renders next frame).
                    resp.context_menu(|ui| {
                        if ui.button(t.edit_path).clicked() {
                            self.open_edit();
                            ui.close();
                        }
                        if ui.button(t.delete_entry).clicked() {
                            self.delete_selected();
                            ui.close();
                        }
                    });
                });
            }
        });
        if let Some(i) = clicked {
            self.selected_item = Some(i);
        }
        if let Some(i) = dbl {
            self.selected_item = Some(i);
            self.open_edit();
        }
        if let Some(i) = ctx_at {
            self.selected_item = Some(i);
        }
    }

    fn ui_item_table(&mut self, ui: &mut egui::Ui) {
        let t = self.t;
        let dirty = self.dirty;
        let Some(doc) = self.file.as_ref() else {
            ui.centered_and_justified(|ui| {
                ui.label(t.empty_hint);
            });
            return;
        };
        ui.horizontal(|ui| {
            ui.strong(&doc.label);
            ui.label(format!("— {} {}", doc.dest.entries.len(), t.entries_n));
            if dirty {
                ui.colored_label(egui::Color32::from_rgb(230, 130, 40), t.dirty_marker);
            }
        });
        ui.label(
            egui::RichText::new(doc.path.display().to_string())
                .small()
                .color(egui::Color32::GRAY),
        );
        ui.separator();
        if !self.mismatch_rows.is_empty() {
            ui.label(
                egui::RichText::new(t.muted_rows_hint)
                    .small()
                    .color(egui::Color32::GRAY),
            );
        }
        let lang = self.settings.lang;
        let displays: Vec<Option<String>> = doc
            .dest
            .entries
            .iter()
            .map(|e| {
                opaque_display(doc, e)
                    .or_else(|| shell_ref_display(&e.path, lang))
                    .or_else(|| {
                    if is_knownfolder_ref(&e.path) {
                        // Show GUID references as GUID {<resolved path>}
                        // so the redirection is visible in the list.
                        resolve_knownfolder(&e.path).map(|full| format!("GUID {{{full}}}"))
                    } else {
                        None
                    }
                })
            })
            .collect();
        // LNK target per entry, parsed from the numbered .lnk stream, so
        // DestList and stream contents can be compared at a glance.
        let lnk_displays: Vec<String> = doc
            .dest
            .entries
            .iter()
            .map(|e| {
                let hex = format!("{:x}", destlist::entry_number(&e.fixed));
                doc.streams
                    .iter()
                    .find(|s| s.name.eq_ignore_ascii_case(&hex))
                    .and_then(|s| lnk::current_target(&s.data).ok())
                    .unwrap_or_default()
            })
            .collect();
        let rows: Vec<[String; 6]> = doc
            .dest
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                [
                    format!("#{}", destlist::entry_number(&e.fixed)),
                    if self.invalid_rows.contains(&i) {
                        "x".to_string()
                    } else {
                        "".to_string()
                    },
                    displays[i].clone().unwrap_or_else(|| e.path.clone()),
                    lnk_displays[i].clone(),
                    destlist::format_filetime(destlist::last_used(&e.fixed)),
                    format!(
                        "{}{}{}",
                        destlist::interaction_count(&e.fixed),
                        t.times_unit,
                        if destlist::is_pinned(&e.fixed) {
                            t.pinned_suffix
                        } else {
                            ""
                        }
                    ),
                ]
            })
            .collect();
        let total = ui.available_width();
        let num_w = 70.0f32;
        let date_w = 130.0f32;
        let notes_w = 110.0f32;
        let valid_w = 64.0f32;
        // Auto layout until the user drags a column boundary: the two path
        // columns share the leftover width. The 36px + 24px reserves keep
        // the checkbox column from clipping the last column's text.
        let auto_path_w =
            (total - num_w - date_w - notes_w - valid_w - 36.0 - 24.0).max(160.0) / 2.0;
        let widths: [f32; 6] = if self.settings.col_widths.iter().any(|&w| w > 0.0) {
            self.settings.col_widths
        } else {
            [num_w, valid_w, auto_path_w, auto_path_w, date_w, notes_w]
        };
        // Live filter: keep rows whose entry number / paths / date /
        // interaction text contains the filter (case-insensitive). The
        // original entry index travels with each visible row so selection,
        // checkboxes and edits stay bound to the underlying DestList entry.
        let f = self.item_filter.trim().to_lowercase();
        let matches = |row: &[String; 6]| {
            f.is_empty()
                || [0usize, 2, 3, 4, 5]
                    .iter()
                    .any(|&ci| row[ci].to_lowercase().contains(&f))
        };
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.item_filter)
                    .hint_text(t.item_filter_hint),
            );
            if !f.is_empty() {
                let hits = rows.iter().filter(|row| matches(row)).count();
                ui.label(format!("{}/{}", hits, rows.len()));
            }
            ui.add_enabled_ui(!self.item_filter.is_empty(), |ui| {
                if ui.button("✕").clicked() {
                    self.item_filter.clear();
                }
            });
        });
        let vis: Vec<(usize, [String; 6])> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches(row))
            .map(|(i, row)| (i, row.clone()))
            .collect();
        self.draw_item_table(
            ui,
            [
                t.th_entry,
                t.th_valid,
                t.th_path,
                t.th_lnk_path,
                t.th_last_used,
                t.th_interactions,
            ],
            widths,
            &vis,
        );
    }
}

/// Length of the UTF-8 sequence starting with byte `b`.
fn utf8_char_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

/// Case-insensitive replacement of every occurrence of `old` anywhere in
/// `path` with `new`. Returns None when `old` is empty or does not occur.
fn replace_ci(path: &str, old: &str, new: &str) -> Option<String> {
    let ob = old.as_bytes();
    let pb = path.as_bytes();
    if ob.is_empty() || pb.len() < ob.len() {
        return None;
    }
    let mut out = String::with_capacity(path.len());
    let mut i = 0;
    let mut hits = 0usize;
    while i < pb.len() {
        let mut hit = i + ob.len() <= pb.len();
        if hit {
            for k in 0..ob.len() {
                if pb[i + k].to_ascii_lowercase() != ob[k].to_ascii_lowercase() {
                    hit = false;
                    break;
                }
            }
        }
        if hit {
            out.push_str(new);
            i += ob.len();
            hits += 1;
        } else {
            let len = utf8_char_len(pb[i]);
            out.push_str(&path[i..i + len]);
            i += len;
        }
    }
    if hits == 0 {
        None
    } else {
        Some(out)
    }
}

/// Longest case-insensitive common prefix shared by the given paths, cut
/// back to the last separator so it ends on a directory boundary. Empty
/// when nothing meaningful is shared.
fn common_dir_prefix(paths: &[String]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    let first = paths[0].as_bytes();
    let mut end = first.len();
    for p in &paths[1..] {
        let b = p.as_bytes();
        let mut i = 0;
        while i < end && i < b.len() && first[i].to_ascii_lowercase() == b[i].to_ascii_lowercase() {
            i += 1;
        }
        end = i;
        if end == 0 {
            return String::new();
        }
    }
    let head = &paths[0][..end];
    let mut cut = 0;
    for (i, c) in head.char_indices() {
        if c == '\\' || c == '/' {
            cut = i + c.len_utf8();
        }
    }
    head[..cut].to_string()
}

/// Substitute consecutive `{}` placeholders in `tpl` with `args`, in order.
///
/// `format!` requires a literal format string, but the i18n templates are
/// runtime `String` values, so the placeholders are filled in manually.
fn tr(tpl: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::with_capacity(tpl.len());
    let mut it = args.iter();
    let mut rest = tpl;
    while let Some(pos) = rest.find("{}") {
        out.push_str(&rest[..pos]);
        if let Some(a) = it.next() {
            out.push_str(&a.to_string());
        }
        rest = &rest[pos + 2..];
    }
    out.push_str(rest);
    out
}

fn truncate_est(s: &str, max_w: f32, font_size: f32) -> String {
    let mut w = 0.0f32;
    let mut out = String::new();
    for ch in s.chars() {
        let cw = if ch.is_ascii() {
            font_size * 0.55
        } else {
            font_size
        };
        if w + cw > max_w {
            if !out.is_empty() {
                out.push('…');
            }
            break;
        }
        w += cw;
        out.push(ch);
    }
    out
}

/// Remember the window's position and size so the next launch restores
/// them. Saved only while the window is in a normal (not maximized /
/// minimized / fullscreen) state. The stored position is the outer frame
/// corner and the size the inner content size, so restoring via
/// with_position plus with_inner_size reproduces the user layout.
fn persist_window_rect(app: &mut App, ctx: &egui::Context) {
    let cur = ctx.input(|i| {
        let v = i.viewport();
        let normal = v.maximized.map(|m| !m).unwrap_or(true)
            && v.minimized.map(|m| !m).unwrap_or(true)
            && v.fullscreen.map(|f| !f).unwrap_or(true);
        match (v.outer_rect, v.inner_rect) {
            (Some(o), Some(inner)) if normal => {
                Some([o.min.x, o.min.y, inner.width(), inner.height()])
            }
            _ => None,
        }
    });
    let Some(cur) = cur else {
        return;
    };
    let changed = app.last_win_rect.map_or(true, |p| {
        (cur[0] - p[0]).abs() > 1.0
            || (cur[1] - p[1]).abs() > 1.0
            || (cur[2] - p[2]).abs() > 1.0
            || (cur[3] - p[3]).abs() > 1.0
    });
    if changed {
        app.last_win_rect = Some(cur);
        let mut s = app.settings;
        s.win_rect = cur;
        settings::save(&s);
    }
}

fn load_chinese_font(ctx: &egui::Context) {
    for path in ["C:/Windows/Fonts/simhei.ttf", "C:/Windows/Fonts/msyh.ttc"] {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "cjk".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            for family in [
                egui::FontFamily::Proportional,
                egui::FontFamily::Monospace,
            ] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .insert(0, "cjk".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.fonts_loaded {
            self.fonts_loaded = true;
            load_chinese_font(ui.ctx());
        }
        self.apply_theme(ui.ctx());

        // Remember window position/size so the next launch restores them.
        persist_window_rect(self, ui.ctx());

        // eframe only paints frames in response to input, so while a
        // background check is running and the user sits still the window
        // would go idle and the finished result would sit in the channel
        // until the next click or mouse move. Requesting a repaint every
        // frame keeps the drain loop running so results appear at once.
        if self.checking_invalid || self.validity_pending || self.apps_loading {
            ui.ctx().request_repaint();
        }

        // drain worker messages
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMsg::Scanned(apps) => {
                    self.apps_loading = false;
                    let n_ident = apps.iter().filter(|a| a.identified).count();
                    self.status = Some(StatusMsg {
                        kind: StatusKind::ScanDone,
                        args: vec![apps.len().to_string(), n_ident.to_string()],
                        suffix: None,
                    });
                    // 启动时只填左侧程序列表，右侧条目等用户点击后再加载。
                    self.apps = apps;
                }
                WorkerMsg::Crashed => {
                    self.apps_loading = false;
                    self.status = Some(StatusMsg::new(StatusKind::WorkerCrashed));
                }
                WorkerMsg::Invalid(path, idxs) => {
                    self.checking_invalid = false;
                    // Ignore results that arrived after the user switched files.
                    let matches = self
                        .file
                        .as_ref()
                        .map(|d| d.path == path)
                        .unwrap_or(false);
                    if matches {
                        self.item_checked.clear();
                        self.item_checked.extend(idxs.iter().copied());
                        let n = idxs.len();
                        self.status = Some(if n == 0 {
                            StatusMsg::new(StatusKind::NoInvalid)
                        } else {
                            StatusMsg {
                                kind: StatusKind::CheckedInvalid,
                                args: vec![n.to_string()],
                                suffix: None,
                            }
                        });
                    }
                }
                WorkerMsg::Validity(gen_id, bad, mismatched, lnk_bad) => {
                    if gen_id == self.validity_gen {
                        self.validity_pending = false;
                        self.invalid_rows.clear();
                        self.invalid_rows.extend(bad.iter().copied());
                        self.mismatch_rows.clear();
                        self.mismatch_rows.extend(mismatched.iter().copied());
                        self.lnk_fix_rows.clear();
                        self.lnk_fix_rows.extend(lnk_bad.iter().copied());
                    }
                }
            }
        }

        // snapshot everything the menu/toolbar closures need, so those
        // closures only capture plain locals (Copy) plus `self` mutations
        let t = self.t;
        let has_file = self.file.is_some();
        let has_item = self.selected_item.is_some();
        let dirty = self.dirty;
        let hide_empty = self.settings.hide_empty;
        let cur_theme = self.settings.theme;
        let cur_lang = self.settings.lang;
        let checking = self.checking_invalid || self.validity_pending;
        // The volume-identity repair only makes sense when grey rows exist.
        let has_mismatch = !self.mismatch_rows.is_empty();
        // The batch LNK-target repair only makes sense when such rows exist.
        let has_lnk_fix = !self.lnk_fix_rows.is_empty();

        // menu bar (first panel added = outermost, sits above the toolbar)
        egui::Panel::top("menu_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button(t.menu_file, |ui| {
                    if ui.button(t.open_file).clicked() {
                        ui.close();
                        self.open_file();
                    }
                    ui.add_enabled_ui(has_file, |ui| {
                        if ui.button(t.save_file).clicked() {
                            ui.close();
                            self.do_save();
                        }
                    });
                    ui.add_enabled_ui(has_file, |ui| {
                        if ui.button(t.close_file).clicked() {
                            ui.close();
                            self.do_close_file();
                        }
                    });
                    ui.separator();
                    if ui.button(t.exit).clicked() {
                        ui.close();
                        self.do_exit(ui.ctx());
                    }
                });
                ui.menu_button(t.menu_edit, |ui| {
                    ui.add_enabled_ui(has_item, |ui| {
                        if ui.button(t.edit_path).clicked() {
                            ui.close();
                            self.open_edit();
                        }
                    });
                    ui.add_enabled_ui(has_item, |ui| {
                        if ui.button(t.delete_entry).clicked() {
                            ui.close();
                            self.delete_selected();
                        }
                    });
                    ui.add_enabled_ui(has_file, |ui| {
                        if ui.button(t.delete_checked).clicked() {
                            ui.close();
                            self.delete_checked();
                        }
                    });
                    ui.add_enabled_ui(has_file && !checking, |ui| {
                        let label = if checking { t.checking_btn } else { t.select_invalid };
                        if ui.button(label).clicked() {
                            ui.close();
                            self.select_invalid_items();
                        }
                    });
                    ui.add_enabled_ui(has_file, |ui| {
                        if ui.button(t.batch_fix_paths).clicked() {
                            ui.close();
                            self.open_batch_fix();
                        }
                    });
                    ui.add_enabled_ui(has_mismatch, |ui| {
                        if ui.button(t.fix_volume_identity).clicked() {
                            ui.close();
                            self.fix_volume_identities();
                        }
                    });
                    ui.add_enabled_ui(has_lnk_fix, |ui| {
                        if ui.button(t.fix_lnk_paths).clicked() {
                            ui.close();
                            self.fix_lnk_paths();
                        }
                    });
                });
                ui.menu_button(t.menu_view, |ui| {
                    let mut hide = hide_empty;
                    if ui.checkbox(&mut hide, t.hide_empty).changed() {
                        self.settings.hide_empty = hide;
                        settings::save(&self.settings);
                    }
                    let mut theme_sel = cur_theme;
                    ui.menu_button(t.theme, |ui| {
                        ui.radio_value(
                            &mut theme_sel,
                            settings::ThemePref::Light,
                            t.theme_light,
                        );
                        ui.radio_value(
                            &mut theme_sel,
                            settings::ThemePref::Dark,
                            t.theme_dark,
                        );
                        ui.radio_value(
                            &mut theme_sel,
                            settings::ThemePref::System,
                            t.theme_system,
                        );
                    });
                    if theme_sel != cur_theme {
                        self.set_theme(theme_sel);
                        // Re-apply the visuals in the same frame so the
                        // window repaints immediately instead of lagging
                        // one interaction behind.
                        self.apply_theme(ui.ctx());
                    }
                    let mut lang_sel = cur_lang;
                    ui.menu_button(t.language, |ui| {
                        ui.radio_value(&mut lang_sel, i18n::Lang::Zh, "中文");
                        ui.radio_value(&mut lang_sel, i18n::Lang::En, "English");
                    });
                    if lang_sel != cur_lang {
                        self.set_lang(ui.ctx(), lang_sel);
                    }
                });
            });
        });

        // toolbar
        egui::Panel::top("toolbar").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button(t.open_file).clicked() {
                    self.open_file();
                }
                let save_label = if dirty {
                    format!("{} {}", t.dirty_dot, t.save_file)
                } else {
                    t.save_file.to_owned()
                };
                if ui.button(&save_label).clicked() {
                    self.do_save();
                }
                if ui.button(t.close_file).clicked() {
                    self.do_close_file();
                }
                ui.separator();
                if ui.button(t.refresh).clicked() {
                    self.refresh();
                }
                ui.separator();
                ui.add_enabled_ui(has_item, |ui| {
                    if ui.button(t.edit_path).clicked() {
                        self.open_edit();
                    }
                });
                ui.add_enabled_ui(has_item, |ui| {
                    if ui.button(t.delete_entry).clicked() {
                        self.delete_selected();
                    }
                });
                ui.separator();
                ui.add_enabled_ui(has_file, |ui| {
                    if ui.button(t.delete_checked).clicked() {
                        self.delete_checked();
                    }
                });
                ui.add_enabled_ui(has_file && !checking, |ui| {
                    let label = if checking { t.checking_btn } else { t.select_invalid };
                    if ui.button(label).clicked() {
                        self.select_invalid_items();
                    }
                });
                ui.add_enabled_ui(has_file, |ui| {
                    if ui.button(t.batch_fix_paths).clicked() {
                        self.open_batch_fix();
                    }
                });
                ui.add_enabled_ui(has_mismatch, |ui| {
                    if ui.button(t.fix_volume_identity).clicked() {
                        self.fix_volume_identities();
                    }
                });
                ui.add_enabled_ui(has_lnk_fix, |ui| {
                    if ui.button(t.fix_lnk_paths).clicked() {
                        self.fix_lnk_paths();
                    }
                });
            });
        });

        // 状态栏单独一栏（窗口底部）：保存提示等长文本不再和工具栏按钮重叠。
        egui::Panel::bottom("status_bar").show(ui, |ui| {
            let status = self
                .status
                .as_ref()
                .map(|s| s.text(&self.t, self.settings.lang))
                .unwrap_or_default();
            ui.horizontal(|ui| {
                ui.label(&status);
            });
        });


        // left panel
        egui::Panel::left("left")
            .resizable(true)
            .default_size(300.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text(t.filter_hint),
                    );
                    ui.add_enabled_ui(!self.filter.is_empty(), |ui| {
                        if ui.button("✕").clicked() {
                            self.filter.clear();
                        }
                    });
                });
                ui.separator();
                if self.apps_loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(t.scanning);
                    });
                    return;
                }
                if self.apps.is_empty() {
                    ui.label(t.no_files);
                    return;
                }
                let f = self.filter.to_lowercase();
                let mut to_select = None;
                let mut menu_for: Option<(usize, egui::Pos2)> = None;
                let mut row_clicked = false;
                let cap = 500usize;
                let mut shown = 0usize;
                let mut unidentified_header_shown = false;
                egui::ScrollArea::vertical().id_salt("apps").show(ui, |ui| {
                    for (i, app) in self.apps.iter().enumerate() {
                        if shown >= cap {
                            break;
                        }
                        // "hide apps without jump lists" switch; the open
                        // program stays visible while its deletions are
                        // still unsaved (the file on disk still holds the
                        // entries) and disappears only after the save.
                        if hide_empty && app.count == Some(0) {
                            let staged = self
                                .file
                                .as_ref()
                                .map(|d| d.path == app.path && self.dirty)
                                .unwrap_or(false);
                            if !staged {
                                continue;
                            }
                        }
                        if !f.is_empty()
                            && !app.display.to_lowercase().contains(&f)
                            && !app.identity.to_lowercase().contains(&f)
                        {
                            continue;
                        }
                        if !app.identified && !unidentified_header_shown {
                            unidentified_header_shown = true;
                            ui.separator();
                            ui.colored_label(egui::Color32::GRAY, t.unidentified_header);
                        }
                        shown += 1;
                        let label = match app.count {
                            Some(c) => format!("{} ({})", app.display, c),
                            None => app.display.clone(),
                        };
                        let selected = Some(i) == self.selected_app;
                        let hover = if app.identified {
                            format!("{}\n{}", app.identity, app.path.display())
                        } else {
                            format!("{}\n{}", t.identity_unknown, app.path.display())
                        };
                        let resp = ui
                            .selectable_label(selected, label)
                            .on_hover_text(hover);
                        if resp.clicked() {
                            row_clicked = true;
                            if !selected {
                                to_select = Some(i);
                            }
                        }
                        if resp.secondary_clicked() {
                            menu_for = Some((i, resp.rect.center()));
                        }
                    }
                    if shown >= cap {
                        ui.label(tr(&t.results_capped, &[&cap]));
                    }
                });
                if let Some(i) = to_select {
                    self.select_app(i);
                }
                if row_clicked {
                    self.backup_menu = None;
                }
                if let Some((i, pos)) = menu_for {
                    let (path, display) = match self.apps.get(i) {
                        Some(a) => (a.path.clone(), a.display.clone()),
                        None => (PathBuf::new(), String::new()),
                    };
                    let items: Vec<BackupItem> = backups_for(&path)
                        .into_iter()
                        .map(|bak| {
                            let time = backup_time_str(&bak);
                            let count = load_file_doc(&bak, String::new(), &self.t)
                                .ok()
                                .map(|d| d.dest.entries.len());
                            BackupItem { path: bak, time, count }
                        })
                        .collect();
                    self.backup_menu = Some(BackupMenu { path, display, pos, items });
                }
            });

        // 程序列表右键菜单：显示被右键程序的备份文件列表
        if let Some(menu) = self.backup_menu.clone() {
            let mut close_menu = false;
            let mut restore: Option<(PathBuf, PathBuf, String)> = None;
            let mut delete: Option<PathBuf> = None;
            let app_name = menu.display.clone();
            let win_resp = egui::Window::new(format!("{} — {}", t.backup_menu_title, app_name))
                .anchor(egui::Align2::LEFT_TOP, [menu.pos.x, menu.pos.y])
                .resizable(false)
                .collapsible(false)
                .show(ui.ctx(), |ui| {
                    if menu.items.is_empty() {
                        ui.colored_label(egui::Color32::GRAY, t.no_backups);
                    }
                    for item in &menu.items {
                        let mut label = item.time.clone();
                        if label.is_empty() {
                            label = item
                                .path
                                .file_name()
                                .map(|f| f.to_string_lossy().into_owned())
                                .unwrap_or_default();
                        }
                        if let Some(n) = item.count {
                            label = format!("{} · {}{}", label, n, t.entries_n);
                        }
                        ui.horizontal(|ui| {
                            if ui.button(&label).clicked() {
                                close_menu = true;
                                restore = Some((
                                    menu.path.clone(),
                                    item.path.clone(),
                                    item.time.clone(),
                                ));
                            }
                            if ui.small_button("✕").clicked() {
                                delete = Some(item.path.clone());
                            }
                        });
                    }
                });
            // 点击菜单窗口以外的位置时关闭菜单
            let win_rect = win_resp.map(|r| r.response.rect);
            let clicked_outside = ui.input(|i| {
                i.pointer.primary_clicked()
                    && match (i.pointer.interact_pos(), win_rect) {
                        (Some(pos), Some(rect)) => !rect.contains(pos),
                        (Some(_), None) => true,
                        (None, _) => false,
                    }
            });
            if close_menu || clicked_outside {
                self.backup_menu = None;
            }
            if let Some((path, bak, time_str)) = restore {
                let yes = rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Warning)
                    .set_title(t.dlg_restore_title)
                    .set_description(tr(
                        &t.dlg_restore_desc,
                        &[&time_str, &bak.display().to_string()],
                    ))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show()
                    == rfd::MessageDialogResult::Yes;
                if yes {
                    self.restore_backup(&path, &bak);
                }
            }
            if let Some(bak) = delete {
                let yes = rfd::MessageDialog::new()
                    .set_level(rfd::MessageLevel::Warning)
                    .set_title(t.dlg_del_backup_title)
                    .set_description(tr(&t.dlg_del_backup_desc, &[&bak.display().to_string()]))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show()
                    == rfd::MessageDialogResult::Yes;
                if yes {
                    match std::fs::remove_file(&bak) {
                        Ok(()) => {
                            if let Some(menu) = self.backup_menu.as_mut() {
                                menu.items.retain(|it| it.path != bak);
                            }
                            self.status = Some(StatusMsg {
                                kind: StatusKind::BackupDeleted,
                                args: vec![bak.display().to_string()],
                                suffix: None,
                            });
                        }
                        Err(e) => self.status = Some(StatusMsg {
                            kind: StatusKind::DelBackupFailed,
                            args: vec![e.to_string()],
                            suffix: None,
                        }),
                    }
                }
            }
        }

        // central panel
        egui::CentralPanel::default().show(ui, |ui| {
            self.ui_item_table(ui);
        });

        // edit dialog
        if let Some(ed) = self.edit.clone() {
            let mut new_buf = ed.buf.clone();
            let mut ok = false;
            let mut cancel = false;
            // Keyboard navigation: Tab cycles [input, OK, Cancel], Shift+Tab
            // goes backwards, Enter confirms, Esc cancels. The focused widget
            // gets a highlight outline and egui keyboard focus so typing goes
            // to the input and Space activates a focused button.
            let mut focus = ed.focus;
            let mut focus_set = ed.focus_set;
            let mut tab_moved = false;
            let dlg_seq = self.dlg_seq;
            egui::Window::new(t.dlg_edit_title)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .resizable(false)
                .collapsible(false)
                // egui sizes a fresh window from the 340x420 default during its
                // first sizing pass, and TextEdit clamps desired_width to the
                // available width, which locked the input at ~333px. A wide
                // default gives the sizing pass enough room for the 1120px input.
                .default_width(1160.0)
                .show(ui.ctx(), |ui| {
                    ui.input(|i| {
                        if i.key_pressed(egui::Key::Tab) {
                            tab_moved = true;
                            focus = if i.modifiers.shift {
                                (focus + 2) % 3
                            } else {
                                (focus + 1) % 3
                            };
                        }
                        if i.key_pressed(egui::Key::Escape) {
                            cancel = true;
                        }
                    });
                    ui.label(tr(&t.dlg_entry_num, &[&ed.num]));
                    let text_resp = ui.add(
                        egui::TextEdit::singleline(&mut new_buf)
                            .desired_width(1120.0)
                            .id(ui.make_persistent_id(("dlg_edit_text", dlg_seq))),
                    );
                    ui.colored_label(egui::Color32::GRAY, t.dlg_edit_hint);
                    let (ok_resp, cancel_resp) = ui
                        .horizontal(|ui| {
                            let ok_resp = ui.button(t.dlg_ok);
                            let cancel_resp = ui.button(t.dlg_cancel);
                            (ok_resp, cancel_resp)
                        })
                        .inner;
                    // Focus handling mirrors the batch dialog: egui focus is
                    // pushed only on Tab moves and on the first frame;
                    // afterwards the widget that actually holds focus drives
                    // the index, so mouse clicks move focus freely. egui's
                    // built-in Tab traversal is suppressed with a focus-lock
                    // filter so its give_to_next / widget_next_frame
                    // bookkeeping cannot fight request_focus and desync the
                    // highlight from the real focus when the cycle wraps.
                    let targets: [(usize, egui::Response); 3] = [
                        (0, text_resp.clone()),
                        (1, ok_resp.clone()),
                        (2, cancel_resp.clone()),
                    ];
                    if tab_moved || !focus_set {
                        if let Some((_, r)) = targets.iter().find(|(i, _)| *i == focus) {
                            r.request_focus();
                        }
                        focus_set = true;
                    } else if let Some((i, _)) = targets.iter().find(|(_, r)| r.has_focus()) {
                        focus = *i;
                    }
                    if let Some(lock_id) =
                        targets.iter().find_map(|(_, r)| r.has_focus().then_some(r.id))
                    {
                        ui.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                lock_id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                    ..Default::default()
                                },
                            )
                        });
                    }
                    if ok_resp.clicked() {
                        ok = true;
                    }
                    if cancel_resp.clicked() {
                        cancel = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) && focus != 2 {
                        ok = true;
                    }
                    let fr = match focus {
                        0 => text_resp.rect,
                        1 => ok_resp.rect,
                        _ => cancel_resp.rect,
                    };
                    ui.painter().rect(
                        fr.expand(2.0),
                        4.0,
                        egui::Color32::TRANSPARENT,
                        egui::Stroke::new(1.5, egui::Color32::from_rgb(90, 160, 240)),
                        egui::StrokeKind::Outside,
                    );
                });
            if ok {
                self.confirm_edit(new_buf);
            } else if cancel {
                self.edit = None;
            } else if let Some(doc_ed) = self.edit.as_mut() {
                // Neither confirmed nor cancelled: persist the edited text so it
                // survives into the next frame (egui is immediate mode; a fresh
                // local buffer each frame would otherwise discard the input).
                doc_ed.buf = new_buf;
                doc_ed.focus = focus;
                doc_ed.focus_set = focus_set;
            }
        }

        // batch path-replacement dialog
        if self.batch.is_some() {
            let mut ok = false;
            let mut cancel = false;
            let mut add_rule = false;
            let mut remove: Option<usize> = None;
            // Work on a local copy so rows can be edited and removed freely.
            let mut rules: Vec<(String, String)> = self
                .batch
                .as_ref()
                .map(|b| b.rules.clone())
                .unwrap_or_default();
            // Keyboard navigation mirrors the edit dialog: Tab cycles through
            // the visual order [row old, row new, row delete, ..., add, OK,
            // Cancel], Shift+Tab goes backwards, Enter applies (except when
            // focus sits on a delete/add/cancel button, which keep their own
            // keyboard activation), Esc cancels. The focused widget gets a
            // highlight outline and egui keyboard focus.
            let n_rows = rules.len();
            let total = n_rows * 3 + 3;
            let ok_idx = n_rows * 3 + 1;
            let dlg_seq = self.dlg_seq;
            let mut focus = self
                .batch
                .as_ref()
                .map(|b| b.focus.min(total - 1))
                .unwrap_or(0);
            let mut focus_set = self
                .batch
                .as_ref()
                .map(|b| b.focus_set)
                .unwrap_or(false);
            let mut tab_moved = false;
            egui::Window::new(self.t.dlg_batch_title)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .resizable(true)
                .default_width(680.0)
                .show(ui.ctx(), |ui| {
                    ui.input(|i| {
                        if i.key_pressed(egui::Key::Tab) {
                            tab_moved = true;
                            focus = if i.modifiers.shift {
                                (focus + total - 1) % total
                            } else {
                                (focus + 1) % total
                            };
                        }
                        if i.key_pressed(egui::Key::Escape) {
                            cancel = true;
                        }
                    });
                    ui.colored_label(egui::Color32::GRAY, self.t.dlg_batch_hint);
                    ui.separator();
                    ui.colored_label(
                        egui::Color32::GRAY,
                        format!("{} → {}", self.t.th_old_prefix, self.t.th_new_prefix),
                    );
                    let mut row_resps: Vec<(egui::Response, egui::Response, egui::Response)> =
                        Vec::new();
                    for ri in 0..n_rows {
                        let (old_resp, new_resp, del_resp) = ui
                            .horizontal(|ui| {
                                let old_resp = ui.add(
                                    egui::TextEdit::singleline(&mut rules[ri].0)
                                        .desired_width(270.0)
                                        .id(ui.make_persistent_id(("batch_old", dlg_seq, ri))),
                                );
                                ui.label("→");
                                let new_resp = ui.add(
                                    egui::TextEdit::singleline(&mut rules[ri].1)
                                        .desired_width(270.0)
                                        .id(ui.make_persistent_id(("batch_new", dlg_seq, ri))),
                                );
                                let del_resp = ui.button(self.t.batch_del_rule);
                                (old_resp, new_resp, del_resp)
                            })
                            .inner;
                        if del_resp.clicked() {
                            remove = Some(ri);
                        }
                        row_resps.push((old_resp, new_resp, del_resp));
                    }
                    let add_resp = ui.button(self.t.batch_add_rule);
                    if add_resp.clicked() {
                        add_rule = true;
                    }
                    let (ok_resp, cancel_resp) = ui
                        .horizontal(|ui| {
                            let ok_resp = ui.button(self.t.dlg_ok);
                            let cancel_resp = ui.button(self.t.dlg_cancel);
                            (ok_resp, cancel_resp)
                        })
                        .inner;
                    // Focus handling: egui keyboard focus is pushed only on
                    // Tab moves and on the first frame. Afterwards the
                    // control that actually holds egui focus drives the
                    // index, so mouse clicks move focus between controls
                    // without being stolen back every frame.
                    let mut targets: Vec<(usize, egui::Response)> = Vec::new();
                    for (ri, (o, n, d)) in row_resps.iter().enumerate() {
                        targets.push((ri * 3, o.clone()));
                        targets.push((ri * 3 + 1, n.clone()));
                        targets.push((ri * 3 + 2, d.clone()));
                    }
                    targets.push((n_rows * 3, add_resp.clone()));
                    targets.push((ok_idx, ok_resp.clone()));
                    targets.push((n_rows * 3 + 2, cancel_resp.clone()));
                    if tab_moved || !focus_set {
                        if let Some((_, r)) = targets.iter().find(|(i, _)| *i == focus) {
                            r.request_focus();
                        }
                        focus_set = true;
                    } else if let Some((i, _)) = targets.iter().find(|(_, r)| r.has_focus()) {
                        focus = *i;
                    }
                    // Suppress egui's built-in Tab/arrow traversal on the
                    // widget that holds focus: its give_to_next bookkeeping
                    // fights our request_focus and can desync the highlight
                    // from the real focus when the cycle wraps around.
                    if let Some(lock_id) =
                        targets.iter().find_map(|(_, r)| r.has_focus().then_some(r.id))
                    {
                        ui.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                lock_id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                    ..Default::default()
                                },
                            )
                        });
                    }
                    let fr = targets
                        .iter()
                        .find(|(i, _)| *i == focus)
                        .map(|(_, r)| r.rect)
                        .unwrap_or(egui::Rect::ZERO);
                    if ok_resp.clicked() {
                        ok = true;
                    }
                    if cancel_resp.clicked() {
                        cancel = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && (focus < n_rows * 3 || focus == ok_idx)
                    {
                        ok = true;
                    }
                    ui.painter().rect(
                        fr.expand(2.0),
                        4.0,
                        egui::Color32::TRANSPARENT,
                        egui::Stroke::new(1.5, egui::Color32::from_rgb(90, 160, 240)),
                        egui::StrokeKind::Outside,
                    );
                });
            if ok {
                self.apply_batch_rules(rules);
                self.batch = None;
            } else if cancel {
                self.batch = None;
            } else {
                if add_rule {
                    rules.push((String::new(), String::new()));
                }
                if let Some(ri) = remove {
                    if ri < rules.len() {
                        rules.remove(ri);
                    }
                }
                if let Some(b) = self.batch.as_mut() {
                    b.rules = rules;
                    b.focus = focus;
                    b.focus_set = focus_set;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- CLI

fn run_cli(args: &[String]) -> Option<i32> {
    let mode = args.get(1)?.as_str();
    if mode == "--help" || mode == "-h" || mode == "help" {
        println!(
            "JumpListEdit — Windows 跳转列表编辑器\n\n\
             用法：\n  \
             JumpListEdit                      启动图形界面（浏览/编辑本机跳转列表，或打开 .ms 文件）\n  \
             JumpListEdit --dump <file>        列出 CFB 流并解析 DestList 条目\n  \
             JumpListEdit --roundtrip <src> <out>  读取源文件后原样写出（自检：解析+重写不损坏文件）\n  \
             JumpListEdit --scan               列出本机全部跳转列表文件与身份映射\n  \
             JumpListEdit --remove <file> <substr>  删除路径含 substr 的条目（原地保存，每次备份 .bak）"
        );
        return Some(0);
    }
    let result = match mode {
        "--dump" => cli_dump(args.get(2)?),
        "--roundtrip" => cli_roundtrip(args.get(2)?, args.get(3)?),
        "--scan" => cli_scan(),
        "--remove" => cli_remove(args.get(2)?, args.get(3)?),
        _ => return None,
    };
    Some(match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("错误：{e}");
            1
        }
    })
}

fn cli_dump(path: &str) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let streams = cfb::read_cfb(&data)?;
    println!("流：");
    for s in &streams {
        println!("  {}（{} 字节）", s.name, s.data.len());
    }
    let idx = streams
        .iter()
        .position(|s| s.name.eq_ignore_ascii_case("DestList"))
        .ok_or("文件里没有找到 DestList 流")?;
    let dest = destlist::DestList::parse(&streams[idx].data)?;
    println!("\nDestList：version={}，条目={}", dest.version, dest.entries.len());
    for (i, e) in dest.entries.iter().enumerate() {
        println!(
            "#{:<4} {:<7} {:<16} {:<6} {}",
            i + 1,
            format!("#{}", destlist::entry_number(&e.fixed)),
            destlist::format_filetime(destlist::last_used(&e.fixed)),
            if destlist::is_pinned(&e.fixed) {
                "固定"
            } else {
                ""
            },
            e.path,
        );
    }
    Ok(())
}

fn cli_roundtrip(src: &str, out: &str) -> Result<(), String> {
    let data = std::fs::read(src).map_err(|e| e.to_string())?;
    let streams = cfb::read_cfb(&data)?;
    let idx = streams
        .iter()
        .position(|s| s.name.eq_ignore_ascii_case("DestList"))
        .ok_or("文件里没有找到 DestList 流")?;
    let dest = destlist::DestList::parse(&streams[idx].data)?;
    let mut out_streams = streams.clone();
    out_streams[idx].data = dest.to_bytes();
    let bytes = cfb::write_cfb(&out_streams, "Root Entry")?;
    std::fs::write(out, &bytes).map_err(|e| e.to_string())?;
    println!(
        "roundtrip 成功：{} 字节 -> {} 字节",
        data.len(),
        bytes.len()
    );
    Ok(())
}

fn cli_scan() -> Result<(), String> {
    let t = i18n::Strings::new(i18n::Lang::Zh);
    let entries = apps::scan_machine(&t);
    let dir = apps::automatic_destinations_dir();
    println!("目录：{}", dir.display());
    let n_ident = entries.iter().filter(|a| a.identified).count();
    println!(
        "共 {} 个文件：{} 个已识别身份，{} 个未识别\n",
        entries.len(),
        n_ident,
        entries.len() - n_ident
    );
    for a in &entries {
        let count = a
            .count
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".into());
        let version = a
            .version
            .map(|v| format!("v{v}"))
            .unwrap_or_else(|| "?".into());
        let ident = if a.identified {
            a.identity.clone()
        } else {
            "（身份未知）".to_string()
        };
        println!(
            "{:<40} {:>5}  {:<4}  {}\n    {}",
            a.display,
            count,
            version,
            ident,
            a.path.display()
        );
    }
    Ok(())
}

fn cli_remove(path: &str, substr: &str) -> Result<(), String> {
    let p = Path::new(path);
    let t = i18n::Strings::new(i18n::Lang::Zh);
    let mut doc = load_file_doc(p, String::new(), &t)?;
    let idx = doc
        .dest
        .entries
        .iter()
        .position(|e| e.path.contains(substr));
    match idx {
        Some(i) => {
            let desc = doc.dest.entries[i].path.clone();
            let num = remove_entry_and_stream(&mut doc, i);
            doc.pending_cust_deletes.push(desc.clone());
            let (bak, _warnings) = save_doc(&doc, &t)?;
            println!("已删除条目 #{}：{}", num, desc);
            println!("备份：{}", bak.display());
            Ok(())
        }
        None => {
            println!("没有找到路径含「{substr}」的条目");
            Ok(())
        }
    }
}


// ---------------------------------------------------------------- main

/// Window/taskbar icon: 64x64 RGBA pixels generated from the project icon
/// at build time (assets/icon64.rgba); embedded so no PNG decoder is needed.
const ICON_RGBA: &[u8] = include_bytes!("../assets/icon64.rgba");
const ICON_SIZE: u32 = 64;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = run_cli(&args) {
        std::process::exit(code);
    }
    let settings = settings::load();
    let t = i18n::Strings::new(settings.lang);
    // Restore the last window position/size the user left behind; the
    // zero default means never moved, keep the stock layout.
    let saved = settings.win_rect;
    let has_saved = saved.iter().any(|&v| v > 0.0);
    let viewport = egui::ViewportBuilder::default()
        .with_icon(std::sync::Arc::new(egui::IconData {
            rgba: ICON_RGBA.to_vec(),
            width: ICON_SIZE,
            height: ICON_SIZE,
        }))
        .with_inner_size(if has_saved {
            [saved[2], saved[3]]
        } else {
            [1150.0, 720.0]
        })
        .with_min_inner_size([880.0, 500.0])
        .with_title(t.app_title);
    let viewport = if has_saved {
        viewport.with_position([saved[0], saved[1]])
    } else {
        viewport
    };
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    if let Err(e) = eframe::run_native(
        "JumpListEdit",
        options,
        Box::new(|_cc| Ok(Box::new(App::new()))),
    ) {
        eprintln!("致命错误：{e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod roundtrip_tests {
    /// End-to-end pipeline test: load the test fixture, rename entry 0 and
    /// remove the last entry, write the whole file back with the CFB writer,
    /// then re-read it with our own reader and check both edits survived.
    /// (External validation with JLECmd is done separately on the produced
    /// file.) Skipped silently when the fixture is absent.
    #[test]
    fn rename_and_remove_roundtrip() {
        let src = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/explorer.automaticDestinations-ms"));
        let Ok(data) = std::fs::read(src) else {
            eprintln!("test fixture missing, skipping");
            return;
        };
        let mut streams = crate::cfb::read_cfb(&data).expect("read_cfb");
        let idx = streams
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case("DestList"))
            .expect("DestList stream");
        let mut dest = crate::destlist::DestList::parse(&streams[idx].data).expect("parse");
        let n = dest.entries.len();
        assert!(n >= 2, "expected at least 2 entries, got {n}");

        let marker = concat!(env!("CARGO_MANIFEST_DIR"), "/test/roundtrip_marker.txt");
        dest.set_path(
            0,
            marker,
            &crate::i18n::Strings::new(crate::i18n::Lang::En),
        )
        .expect("set_path");
        let removed_num = dest.remove(n - 1);
        streams[idx].data = dest.to_bytes();
        let out = crate::cfb::write_cfb(&streams, "Root Entry").expect("write_cfb");

        let out_path = concat!(env!("CARGO_MANIFEST_DIR"), "/test/roundtrip_out.ms");
        std::fs::write(out_path, &out).expect("write output");

        // Re-read with our own reader: both edits must survive.
        let back = std::fs::read(out_path).expect("read back");
        let re = crate::cfb::read_cfb(&back).expect("re-read");
        let ridx = re
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case("DestList"))
            .expect("DestList stream");
        let red = crate::destlist::DestList::parse(&re[ridx].data).expect("re-parse");
        assert_eq!(red.entries.len(), n - 1, "entry count after remove");
        assert!(
            red.entries.iter().any(|e| e.path == marker),
            "renamed path not found after roundtrip"
        );
        assert!(
            !red
                .entries
                .iter()
                .any(|e| crate::destlist::entry_number(&e.fixed) == removed_num),
            "removed entry still present"
        );
    }

    /// End-to-end save path: a staged rename makes save_doc rewrite the
    /// numbered lnk stream's target so the jump list menu shows the new
    /// name. Skipped silently when the fixture is absent.
    #[test]
    fn staged_rename_syncs_lnk_stream() {
        let src = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_e2e_src.ms"));
        if src.exists() {
            let work = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/lnk_e2e_work.ms"));
            std::fs::copy(src, work).expect("copy fixture");
            let tstr = crate::i18n::Strings::new(crate::i18n::Lang::En);
            let mut doc = crate::load_file_doc(work, String::new(), &tstr).expect("load");
            let idx = 0;
            let new_path = doc.dest.entries[idx].path.clone();
            let num = crate::destlist::entry_number(&doc.dest.entries[idx].fixed);
            doc.pending_renames.push((
                num,
                doc.dest.entries[idx].path.clone(),
                new_path.clone(),
            ));
            let (_bak, warnings) = crate::save_doc(&doc, &tstr).expect("save");
            assert!(warnings.is_empty(), "warnings: {warnings:?}");
            let back = std::fs::read(work).expect("read back");
            let streams = crate::cfb::read_cfb(&back).expect("re-read");
            let hex = format!("{num:x}");
            let s = streams
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(&hex))
                .expect("lnk stream");
            let target = crate::lnk::current_target(&s.data).expect("current_target");
            assert_eq!(target, new_path, "lnk target not synced");
            let _ = std::fs::remove_file(work);
        } else {
            eprintln!("fixture missing, skipping");
        }
    }

    /// CustomDestinations twin sync: a staged rename must also rewrite the
    /// matching record inside the sibling `.customDestinations-ms` file,
    /// keeping the preamble and all other records byte-identical.
    #[test]
    fn cust_twin_sync_renames_record() {
        let src = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/cust_e2e_src.customDestinations-ms"));
        if !src.exists() {
            eprintln!("fixture missing, skipping");
            return;
        }
        let base = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/cust_e2e"));
        let _ = std::fs::remove_dir_all(base);
        let auto_dir = base.join("AutomaticDestinations");
        let cust_dir = base.join("CustomDestinations");
        std::fs::create_dir_all(&auto_dir).expect("mkdir auto");
        std::fs::create_dir_all(&cust_dir).expect("mkdir cust");
        let auto = auto_dir.join("e2eapp.automaticDestinations-ms");
        let cust = cust_dir.join("e2eapp.customDestinations-ms");
        std::fs::copy(src, &cust).expect("copy fixture");

        let scan = |d: &[u8]| -> Vec<usize> {
            let mut v = Vec::new();
            let mut i = 0;
            while i + crate::LNK_SIGNATURE.len() <= d.len() {
                if d[i..i + crate::LNK_SIGNATURE.len()] == crate::LNK_SIGNATURE {
                    v.push(i);
                    i += crate::LNK_SIGNATURE.len();
                } else {
                    i += 1;
                }
            }
            v
        };
        let before = std::fs::read(&cust).expect("read");
        let starts0 = scan(&before);
        assert!(starts0.len() >= 1, "no LNK records in fixture");
        let rec0 = &before[starts0[0]..starts0.get(1).copied().unwrap_or(before.len())];
        let target = crate::lnk::current_target(rec0).expect("current_target");
        let sep = target.rfind('\\').expect("path separator");
        let new_path = format!("{}1{}", &target[..=sep], &target[sep + 1..]);

        let warnings = crate::sync_custom_destinations(
            &auto,
            &[(target.clone(), new_path.clone())],
            &crate::i18n::Strings::new(crate::i18n::Lang::En),
        )
        .expect("sync ok")
            .expect("cust file existed");
        assert!(warnings.is_empty(), "warnings: {warnings:?}");
        let baks: Vec<String> = std::fs::read_dir(&cust_dir)
            .expect("read dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("e2eapp.customDestinations-ms.") && n.ends_with(".bak"))
            .collect();
        assert!(!baks.is_empty(), "no backup");

        let after = std::fs::read(&cust).expect("read back");
        assert_eq!(&after[..starts0[0]], &before[..starts0[0]], "preamble changed");
        let starts1 = scan(&after);
        assert_eq!(starts1.len(), starts0.len(), "record count changed");
        let targets = |d: &[u8], starts: &[usize]| -> Vec<String> {
            starts
                .iter()
                .enumerate()
                .map(|(i, &s)| {
                    let e = starts.get(i + 1).copied().unwrap_or(d.len());
                    crate::lnk::current_target(&d[s..e]).expect("target")
                })
                .collect()
        };
        let t0 = targets(&before, &starts0);
        let t1 = targets(&after, &starts1);
        assert_eq!(t0.len(), t1.len());
        let mut renamed_seen = false;
        for (a, b) in t0.iter().zip(&t1) {
            if b.eq_ignore_ascii_case(&new_path) {
                renamed_seen = true;
            } else {
                assert_eq!(a, b, "unrelated record changed");
            }
        }
        assert!(renamed_seen, "renamed record not found");
        let _ = std::fs::remove_dir_all(base);
    }

    /// CustomDestinations twin deletion: removing a record must drop only
    /// the matching record, keep the preamble and all other records intact
    /// and write a timestamped backup.
    #[test]
    fn cust_twin_remove_drops_record() {
        let src = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/cust_e2e_src.customDestinations-ms"));
        if !src.exists() {
            eprintln!("fixture missing, skipping");
            return;
        }
        let base = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/test/cust_rm_e2e"));
        let _ = std::fs::remove_dir_all(base);
        let auto_dir = base.join("AutomaticDestinations");
        let cust_dir = base.join("CustomDestinations");
        std::fs::create_dir_all(&auto_dir).expect("mkdir auto");
        std::fs::create_dir_all(&cust_dir).expect("mkdir cust");
        let auto = auto_dir.join("e2eapp.automaticDestinations-ms");
        let cust = cust_dir.join("e2eapp.customDestinations-ms");
        std::fs::copy(src, &cust).expect("copy fixture");

        let scan = |d: &[u8]| -> Vec<usize> {
            let mut v = Vec::new();
            let mut i = 0;
            while i + crate::LNK_SIGNATURE.len() <= d.len() {
                if d[i..i + crate::LNK_SIGNATURE.len()] == crate::LNK_SIGNATURE {
                    v.push(i);
                    i += crate::LNK_SIGNATURE.len();
                } else {
                    i += 1;
                }
            }
            v
        };
        let targets_of = |d: &[u8], starts: &[usize]| -> Vec<String> {
            starts
                .iter()
                .enumerate()
                .map(|(i, &s)| {
                    let e = starts.get(i + 1).copied().unwrap_or(d.len());
                    crate::lnk::current_target(&d[s..e]).expect("target")
                })
                .collect()
        };
        let before = std::fs::read(&cust).expect("read");
        let starts0 = scan(&before);
        assert!(starts0.len() >= 2, "fixture needs at least 2 records");
        let t0 = targets_of(&before, &starts0);

        let removed = crate::cust_remove_records(
            &auto,
            std::slice::from_ref(&t0[0]),
            &crate::i18n::Strings::new(crate::i18n::Lang::En),
        )
        .expect("remove ok")
            .expect("cust file existed");
        assert_eq!(removed, 1, "expected exactly 1 removed record");
        let baks: Vec<String> = std::fs::read_dir(&cust_dir)
            .expect("read dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("e2eapp.customDestinations-ms.") && n.ends_with(".bak"))
            .collect();
        assert!(!baks.is_empty(), "no backup");

        let after = std::fs::read(&cust).expect("read back");
        assert_eq!(&after[..starts0[0]], &before[..starts0[0]], "preamble changed");
        let starts1 = scan(&after);
        assert_eq!(starts1.len(), starts0.len() - 1, "record count wrong");
        let t1 = targets_of(&after, &starts1);
        for t in t0.iter().skip(1) {
            assert!(
                t1.iter().any(|x| x.eq_ignore_ascii_case(t)),
                "unrelated record lost: {t}"
            );
        }
        assert!(
            !t1.iter().any(|x| x.eq_ignore_ascii_case(&t0[0])),
            "removed record still present"
        );
        let _ = std::fs::remove_dir_all(base);
    }


    #[test]
    fn shell_ref_detected_and_named() {
        let p = "::{26EE0668-A00A-44D7-9371-BEB064C98683}\\\\0\\\\::{AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE}";
        assert!(crate::is_shell_ref(p));
        assert!(crate::path_root(p).is_empty());
        assert_eq!(
            crate::shell_ref_display(p, crate::i18n::Lang::Zh).as_deref(),
            Some("控制面板\\Shell{AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE}")
        );
        assert_eq!(
            crate::shell_ref_display("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", crate::i18n::Lang::Zh).as_deref(),
            Some("此电脑")
        );
        assert!(!crate::is_shell_ref("C:\\Users\\note.txt"));
    }

    #[test]

    fn knownfolder_resolves_to_real_path() {
        // Regression test: the GUID layout and the UTF-16 result string
        // were both buggy before; Desktop must resolve to a full path.
        let r = crate::resolve_knownfolder(
            "knownfolder:{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}"
        );
        let full = r.expect("resolve");
        assert!(full.len() > 4, "truncated: {full}");
        assert!(full.contains(":\\"), "no drive: {full}");
        assert!(crate::entry_path_exists(
            "knownfolder:{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}"
        ));
    }
}
