// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Concat contributors

//! Home-only, fail-closed project deletion. Removing a Recent entry is a
//! different operation (see `projects::forget`) and never touches the disk.
//! This module deliberately has no recursive delete or permanent fallback.

use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::path::{Component, Path, PathBuf};

use crate::projects;

#[derive(Clone, Debug)]
pub struct DeleteTarget {
    /// The canonical directory shown in the confirmation and recycled.
    pub path: PathBuf,
    /// The exact name the user must type to authorize the operation.
    pub name: String,
}

fn unsafe_link(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    // Windows directory junctions, mount points, cloud placeholders and
    // other reparse points are not all reported by FileType::is_symlink.
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

fn same_or_inside(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let spelling = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
        let path = spelling(path);
        let root = spelling(root);
        return path == root || path.starts_with(&(root.trim_end_matches('\\').to_owned() + "\\"));
    }
    #[cfg(not(windows))]
    {
        path == root || path.starts_with(root)
    }
}

fn check_path(path: &Path, config: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err("Delete Project requires an absolute, unambiguous folder path".into());
    }
    // Never treat a volume root, its immediate child, a user/desktop root,
    // or any directory containing application configuration as a project.
    if path.parent().and_then(Path::parent).is_none() {
        return Err("Delete Project refuses a filesystem root or volume-level folder".into());
    }
    for part in path.ancestors() {
        let meta = fs::symlink_metadata(part)
            .map_err(|e| format!("Cannot verify {}: {e}", part.display()))?;
        if unsafe_link(&meta) {
            return Err(format!(
                "Delete Project refuses a symlink, junction or reparse point: {}",
                part.display()
            ));
        }
    }
    let root = fs::canonicalize(path)
        .map_err(|e| format!("Cannot resolve project directory {}: {e}", path.display()))?;
    if !root.is_dir() {
        return Err(format!("Project is not a directory: {}", root.display()));
    }
    let protected = [
        std::env::home_dir(),
        std::env::home_dir().map(|p| p.join("Desktop")),
        std::env::home_dir().map(|p| p.join("Documents")),
        Some(config.to_owned()),
        config.parent().map(Path::to_path_buf),
    ];
    for dir in protected.into_iter().flatten() {
        if let Ok(real) = fs::canonicalize(dir) {
            if same_or_inside(&real, &root) {
                return Err(format!(
                    "Delete Project refuses a home, Desktop, application or shared parent directory: {}",
                    root.display()
                ));
            }
        }
    }
    // Refuse an embedded project (or a project already inside another
    // project) rather than recycling a folder with unrelated ownership.
    for ancestor in root.ancestors().skip(1) {
        if projects::is_project(ancestor) {
            return Err("Nested projects cannot be deleted from Recent Projects".into());
        }
    }
    Ok(root)
}

fn scan_tree(root: &Path) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for item in fs::read_dir(&folder)
            .map_err(|e| format!("Cannot inspect project folder {}: {e}", folder.display()))?
        {
            let item = item.map_err(|e| format!("Cannot inspect project contents: {e}"))?;
            let path = item.path();
            let meta = fs::symlink_metadata(&path)
                .map_err(|e| format!("Cannot inspect {}: {e}", path.display()))?;
            if unsafe_link(&meta) {
                return Err(format!(
                    "Project contains a symlink, junction or reparse point; unlink it manually before deletion: {}",
                    path.display()
                ));
            }
            if meta.is_dir() {
                if projects::is_project(&path) {
                    return Err(format!(
                        "Project contains another project; deletion is blocked: {}",
                        path.display()
                    ));
                }
                stack.push(path);
            } else if !meta.is_file() {
                return Err(format!(
                    "Project contains an unsupported filesystem entry: {}",
                    path.display()
                ));
            } else if item.file_name().to_string_lossy().contains(".saving.") {
                return Err("Project has an in-progress save; close it before deletion".into());
            }
        }
    }
    Ok(())
}

fn refers_to(value: &serde_json::Value, other: &Path, target: &Path) -> bool {
    match value {
        serde_json::Value::String(s) => {
            let p = Path::new(s);
            // Paths, not arbitrary titles/IDs. Relative source media and
            // outputs are interpreted relative to the owning project.
            if !p.is_absolute()
                && !s.starts_with("../")
                && !s.starts_with("..\\")
                && !s.starts_with("./")
                && !s.starts_with(".\\")
            {
                return false;
            }
            let path = if p.is_absolute() { p.to_path_buf() } else { other.join(p) };
            let resolved = fs::canonicalize(&path).unwrap_or(path);
            same_or_inside(&resolved, target)
        }
        serde_json::Value::Array(values) => values.iter().any(|v| refers_to(v, other, target)),
        serde_json::Value::Object(values) => values.values().any(|v| refers_to(v, other, target)),
        _ => false,
    }
}

// Cloud GPU Queue stores the project path independently from the active
// editor. A queued, uploading or rendering job is an external consumer of
// this directory; closing the editor does not make its source disposable.
#[cfg(windows)]
fn protect_gpu_queue(target: &Path) -> Result<(), String> {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return Err("Cannot verify active GPU Queue without LOCALAPPDATA".into());
    };
    let queue = PathBuf::from(local)
        .join("Concat").join("GPU").join("Queue").join("queue.json");
    let bytes = match fs::read(&queue) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("Cannot inspect GPU Queue {}: {e}", queue.display())),
    };
    let data: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Cannot safely read GPU Queue state: {e}"))?;
    let jobs = data.get("jobs").and_then(serde_json::Value::as_array)
        .ok_or("GPU Queue has no valid jobs list; deletion blocked")?;
    for job in jobs {
        let path = job.get("project").and_then(serde_json::Value::as_str)
            .ok_or("GPU Queue has an invalid project path; deletion blocked")?;
        let phase = job.get("phase").and_then(serde_json::Value::as_str)
            .ok_or("GPU Queue has an invalid phase; deletion blocked")?;
        if matches!(phase, "Completed" | "Cancelled") {
            continue;
        }
        let path = fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
        if same_or_inside(&path, target) || same_or_inside(target, &path) {
            return Err(format!(
                "Project has an active or queued GPU job ({phase}). Cancel/finish the queue job first"
            ));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn protect_gpu_queue(_target: &Path) -> Result<(), String> {
    Ok(())
}

fn protect_other_projects(config: &Path, target: &Path, selected: &str) -> Result<(), String> {
    let mut paths = Vec::new();
    for recent in projects::recents(config) {
        if recent.info.path != selected {
            paths.push(PathBuf::from(recent.info.path));
        }
    }
    // Include projects no longer in Recents but in the same parent folder.
    // These are common sources of reusable media and nested output folders.
    if let Some(parent) = target.parent() {
        for entry in fs::read_dir(parent)
            .map_err(|e| format!("Cannot verify neighboring projects: {e}"))?
        {
            let entry = entry.map_err(|e| format!("Cannot inspect neighbor: {e}"))?;
            if entry.file_type().map_err(|e| e.to_string())?.is_dir()
                && projects::is_project(&entry.path())
            {
                paths.push(entry.path());
            }
        }
    }
    let mut seen = HashSet::new();
    for path in paths {
        if !path.exists() {
            continue;
        }
        let real = fs::canonicalize(&path)
            .map_err(|e| format!("Cannot verify another project {}: {e}", path.display()))?;
        if !seen.insert(real.clone()) {
            continue;
        }
        if real == target {
            if path != target && path.to_string_lossy() != selected {
                return Err("Another project entry references the same physical folder; deletion blocked".into());
            }
            continue;
        }
        if same_or_inside(&real, target) || same_or_inside(target, &real) {
            return Err(format!(
                "Another project shares or nests the selected directory: {}",
                real.display()
            ));
        }
        if !projects::is_project(&real) {
            continue;
        }
        let document = projects::read_document(&real.to_string_lossy())
            .map_err(|e| format!("Cannot check shared references in {}: {e}", real.display()))?
            .ok_or_else(|| format!("Other project has no readable manifest: {}", real.display()))?;
        if refers_to(&document, &real, target) {
            return Err(format!(
                "Another project references media/output inside this folder: {}",
                real.display()
            ));
        }
    }
    Ok(())
}

/// Checks the exact card/manifest identity, physical location and known
/// sharing relationships. Called when the dialog opens AND immediately
/// before recycling, so a stale dialog cannot authorize a different folder.
pub fn prepare(
    config: &Path,
    selected_path: &str,
    expected_name: &str,
    active_path: Option<&str>,
) -> Result<DeleteTarget, String> {
    let recent = projects::recents(config).into_iter()
        .find(|r| r.info.path == selected_path)
        .ok_or("Project is no longer in Recent Projects; nothing was deleted")?;
    if recent.info.name != expected_name {
        return Err("Project was renamed since confirmation; please review it again".into());
    }
    if active_path.is_some_and(|p| projects::same_path(p, selected_path)) {
        return Err("Close the active project (and save changes) before deleting it".into());
    }
    let root = check_path(Path::new(selected_path), config)?;
    let manifest = projects::manifest_path(&root);
    let meta = fs::symlink_metadata(&manifest)
        .map_err(|e| format!("Project manifest is missing or inaccessible: {e}"))?;
    if !meta.is_file() || unsafe_link(&meta) {
        return Err("Project manifest is not an ordinary file".into());
    }
    let info = projects::open(&root.to_string_lossy())?;
    if info.name != expected_name {
        return Err("Project manifest name changed; please reopen the delete confirmation".into());
    }
    scan_tree(&root)?;
    protect_other_projects(config, &root, selected_path)?;
    protect_gpu_queue(&root)?;
    Ok(DeleteTarget { path: root, name: expected_name.to_owned() })
}

/// Recycles the directory *only* after rechecking. A failure never calls
/// `remove_dir_all` or `forget`, and leaves the Recent card in place.
pub fn recycle(
    config: &Path,
    selected_path: &str,
    expected_name: &str,
    active_path: Option<&str>,
) -> Result<(), String> {
    // Serialize the handoff with every current Windows ProjectLock::acquire.
    // The gate is a kernel object, not an open file in the directory being moved.
    #[cfg(windows)]
    let _open_gate = crate::lock::ProjectOpenGate::acquire()
        .map_err(|e| format!("Cannot protect project recycling: {e}"))?;
    let target = prepare(config, selected_path, expected_name, active_path)?;
    let guard = crate::lock::ProjectLock::acquire(&target.path, "recycle")
        .map_err(|e| format!("Project is locked or unavailable: {e}"))?;
    // Revalidate while the editing lock is held, before releasing its handle.
    let verified = prepare(config, selected_path, expected_name, active_path)?;
    if verified.path != target.path {
        return Err("Project folder changed during delete confirmation; nothing was recycled".into());
    }
    // On Windows an open descendant handle can prevent the shell from moving
    // its parent folder, even when FILE_SHARE_DELETE is enabled. Keep the
    // external gate held until shell completion and Recent metadata update.
    #[cfg(windows)]
    drop(guard);
    #[cfg(not(windows))]
    let _guard = guard;
    recycle_directory_with_retry(&target.path)?;
    match fs::symlink_metadata(&target.path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!(
            "Recycle Bin returned but the project folder cannot be verified: {e}. Recent entry kept."
        )),
        Ok(_) => return Err("Project is still on disk after recycling; Recent entry kept".into()),
    }
    projects::forget(config, selected_path).map_err(|e| format!(
        "Project moved to Recycle Bin, but Recent metadata could not be updated: {e}"
    ))
}

fn is_transient_recycle_conflict(error:&str)->bool{
    let lower=error.to_ascii_lowercase();
    ["0x80270028","0x80070020","0x80070021","sharing violation","lock violation"]
        .iter().any(|marker|lower.contains(*marker))
}

fn recycle_directory_with_retry(path:&Path)->Result<(),String>{
    const BACKOFF_MS:[u64;4]=[100,250,500,1000];
    for attempt in 0..=BACKOFF_MS.len(){
        match recycle_directory(path){
            Ok(())=>return Ok(()),
            Err(error) if is_transient_recycle_conflict(&error)&&attempt<BACKOFF_MS.len()=>{
                std::thread::sleep(std::time::Duration::from_millis(BACKOFF_MS[attempt]));
            }
            Err(error) if is_transient_recycle_conflict(&error)=>{
                return Err(format!(
                    "{error}. Windows still reports a sharing/lock conflict after {} bounded attempts; close the application or preview using the folder and retry. The Recent entry was preserved.",
                    BACKOFF_MS.len()+1
                ));
            }
            Err(error)=>return Err(error),
        }
    }
    unreachable!("bounded recycle retry always returns")
}

#[cfg(windows)]
fn recycle_directory(path: &Path) -> Result<(), String> {
    // A dedicated STA owns the COM objects; works from an MTA or a GUI
    // thread without changing the caller's COM apartment.
    let path = path.to_owned();
    std::thread::Builder::new().name("project-recycle".into())
        .spawn(move || native_recycle::run(&path))
        .map_err(|e| format!("Cannot start native Recycle Bin operation: {e}"))?
        .join().map_err(|_| "Native Recycle Bin worker failed".to_owned())?
}

#[cfg(windows)]
mod native_recycle {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use windows::core::{implement, HRESULT, PCWSTR, PWSTR, Ref, Result as WinResult};
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, CoCreateInstance,
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CLSCTX_INPROC_SERVER};
    use windows::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmStartSession, RM_PROCESS_INFO,
    };

    use windows::Win32::UI::Shell::{IFileOperation, IFileOperationProgressSink,
        IFileOperationProgressSink_Impl, IShellItem, FileOperation,
        SHCreateItemFromParsingName, SHQueryRecycleBinW, SHQUERYRBINFO,
        FOF_ALLOWUNDO, FOFX_RECYCLEONDELETE, FOFX_EARLYFAILURE, FOF_NOERRORUI,
        FOF_SILENT, TSF_DELETE_RECYCLE_IF_POSSIBLE};

    struct RestartManagerSession(u32);

    impl Drop for RestartManagerSession {
        fn drop(&mut self) {
            unsafe { let _ = RmEndSession(self.0); }
        }
    }

    fn restart_manager_lockers(root: &Path) -> Result<Vec<String>, String> {
        let mut resources = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        const MAX_REGISTERED_FILES: usize = 4096;
        while let Some(folder) = pending.pop() {
            let Ok(entries) = fs::read_dir(&folder) else { continue; };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = fs::symlink_metadata(&path) else { continue; };
                if unsafe_link(&metadata) { continue; }
                let kind = metadata.file_type();
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_file() {
                    resources.push(path);
                    if resources.len() >= MAX_REGISTERED_FILES { break; }
                }
            }
            if resources.len() >= MAX_REGISTERED_FILES { break; }
        }

        if resources.is_empty() {
            return Ok(Vec::new());
        }
        let wide_resources = resources.iter()
            .map(|path| path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        let file_names = wide_resources.iter()
            .map(|path| PCWSTR(path.as_ptr()))
            .collect::<Vec<_>>();

        let mut handle = 0u32;
        let mut session_key = [0u16; 33];
        let start = unsafe { RmStartSession(&mut handle, Some(0), PWSTR(session_key.as_mut_ptr())) };
        if start.0 != 0 {
            return Err(format!("Restart Manager session start failed (0x{:08X})", start.0));
        }
        let _session = RestartManagerSession(handle);

        let registered = unsafe { RmRegisterResources(handle, Some(&file_names), None, None) };
        if registered.0 != 0 {
            return Err(format!("Restart Manager resource registration failed (0x{:08X})", registered.0));
        }

        for _ in 0..3 {
            let mut needed = 0u32;
            let mut count = 0u32;
            let mut reboot_reasons = 0u32;
            let first = unsafe { RmGetList(handle, &mut needed, &mut count, None, &mut reboot_reasons) };
            if first.0 == 0 && needed == 0 {
                return Ok(Vec::new());
            }
            if first.0 != 234 && first.0 != 0 {
                return Err(format!("Restart Manager process query failed (0x{:08X})", first.0));
            }
            if needed == 0 {
                return Ok(Vec::new());
            }

            let mut processes = vec![RM_PROCESS_INFO::default(); needed.min(512) as usize];
            count = processes.len() as u32;
            let status = unsafe {
                RmGetList(handle, &mut needed, &mut count, Some(processes.as_mut_ptr()), &mut reboot_reasons)
            };
            if status.0 == 234 {
                if count == 0 { continue; }
            } else if status.0 != 0 {
                return Err(format!("Restart Manager process details failed (0x{:08X})", status.0));
            }
            let more_available = needed as usize > processes.len();
            processes.truncate((count as usize).min(processes.len()));
            let total = processes.len();
            let mut details = processes.iter().take(10).map(|process| {
                let end = process.strAppName.iter().position(|character| *character == 0)
                    .unwrap_or(process.strAppName.len());
                let name = String::from_utf16_lossy(&process.strAppName[..end]);
                let name = if name.is_empty() { "Unknown process".to_owned() } else { name };
                format!("{name} (PID {})", process.Process.dwProcessId)
            }).collect::<Vec<_>>();
            if total > 10 {
                details.push(format!("{} additional process entries omitted", total - 10));
            }
            if more_available {
                details.push("More locking processes may be present".to_owned());
            }
            return Ok(details);
        }
        Err("Restart Manager process list changed repeatedly during inspection".into())
    }

    fn locking_process_details(root: &Path) -> String {
        match restart_manager_lockers(root) {
            Ok(processes) if !processes.is_empty() => {
                format!(" Locking process information: {}.", processes.join("; "))
            }
            Ok(_) => " Windows Restart Manager did not identify a process using the registered project files.".into(),
            Err(error) => format!(" Locking process information unavailable: {error}."),
        }
    }

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) { unsafe { CoUninitialize(); } }
    }

    fn denied() -> windows::core::Error {
        windows::core::Error::from_hresult(E_FAIL)
    }

    // Refuse a shell request to delete permanently, even when the volume
    // reports a Recycle Bin but this particular item cannot be recycled.
    #[implement(IFileOperationProgressSink)]
    struct RecycleSink {
        recycled: Arc<AtomicBool>,
    }

    #[allow(non_snake_case)]
    impl IFileOperationProgressSink_Impl for RecycleSink_Impl {
        fn StartOperations(&self) -> WinResult<()> { Ok(()) }
        fn FinishOperations(&self, hr: HRESULT) -> WinResult<()> { hr.ok() }
        fn PreDeleteItem(&self, flags: u32, _: Ref<'_, IShellItem>) -> WinResult<()> {
            if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
                return Err(denied());
            }
            Ok(())
        }
        fn PostDeleteItem(&self, _: u32, _: Ref<'_, IShellItem>, hr: HRESULT,
            created: Ref<'_, IShellItem>) -> WinResult<()> {
            hr.ok()?;
            if created.is_null() { return Err(denied()); }
            self.recycled.store(true, Ordering::Release);
            Ok(())
        }
        fn PreRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Err(denied()) }
        fn PostRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Err(denied()) }
        fn PreMoveItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Err(denied()) }
        fn PostMoveItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Err(denied()) }
        fn PreCopyItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Err(denied()) }
        fn PostCopyItem(&self, _: u32, _: Ref<'_, IShellItem>, _: Ref<'_, IShellItem>, _: &PCWSTR, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Err(denied()) }
        fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> WinResult<()> { Err(denied()) }
        fn PostNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, _: HRESULT, _: Ref<'_, IShellItem>) -> WinResult<()> { Err(denied()) }
        fn UpdateProgress(&self, _: u32, _: u32) -> WinResult<()> { Ok(()) }
        fn ResetTimer(&self) -> WinResult<()> { Ok(()) }
        fn PauseTimer(&self) -> WinResult<()> { Ok(()) }
        fn ResumeTimer(&self) -> WinResult<()> { Ok(()) }
    }

    pub(super) fn run(path: &Path) -> Result<(), String> {
        // Shell parsing accepts an ordinary local drive path. Never turn
        // UNC/device paths into another target by stripping their prefix.
        let text = path.to_str().ok_or("Project path is not valid Unicode")?;
        let local = text.strip_prefix(r"\\?\").unwrap_or(text);
        let bytes = local.as_bytes();
        if bytes.len() < 4 || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':' || bytes[2] != b'\\' {
            return Err("Only local fixed-drive projects can be recycled safely".into());
        }
        let volume: Vec<u16> = local[..3].encode_utf16().chain(Some(0)).collect();
        let wide: Vec<u16> = std::ffi::OsStr::new(local).encode_wide().chain(Some(0)).collect();
        // Preserve the exact failing shell stage. Source-access failures can
        // come from an open file handle or an ACL; do not bypass the project
        // lock or retry as a permanent delete.
        let error = |stage: &'static str| move |e: windows::core::Error| {
            let code = e.code().0 as u32;
            let detail = match code {
                0x8027_0028 | 0x8007_0020 | 0x8007_0021 => {
                    format!(" (Windows sharing/lock conflict){}", locking_process_details(path))
                }
                0x8027_0021 => " (source access denied; check folder permissions)".to_owned(),
                _ => String::new(),
            };
            format!("Native Windows Recycle Bin failed during {stage}: {e}{detail}")
        };
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                .ok().map_err(error("COM initialization"))?;
            let _apartment = Apartment;
            if GetDriveTypeW(PCWSTR(volume.as_ptr())) != 3 {
                return Err("Project is not on a local fixed drive; no delete attempted".into());
            }
            let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
                ..Default::default() };
            SHQueryRecycleBinW(PCWSTR(volume.as_ptr()), &mut info).map_err(error("volume Recycle Bin query"))?;
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER).map_err(error("create shell file operation"))?;
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).map_err(error("resolve source item"))?;
            operation.SetOperationFlags(FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE
                | FOF_NOERRORUI | FOF_SILENT).map_err(error("set recycle-only flags"))?;
            let recycled = Arc::new(AtomicBool::new(false));
            let sink: IFileOperationProgressSink = RecycleSink { recycled: recycled.clone() }.into();
            operation.DeleteItem(&item, &sink).map_err(error("queue source item"))?;
            operation.PerformOperations().map_err(error("perform recycle"))?;
            if operation.GetAnyOperationsAborted().map_err(error("verify completion"))?.as_bool()
                || !recycled.load(Ordering::Acquire) {
                return Err("Windows did not confirm a Recycle Bin item; Recent entry retained".into());
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
fn recycle_directory(_path: &Path) -> Result<(), String> {
    Err("Delete Project requires the Windows Recycle Bin. Remove from Recent is still available.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup(name: &str) -> (TempDir, PathBuf, projects::ProjectInfo) {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let projects_dir = root.path().join("my-projects");
        fs::create_dir_all(&projects_dir).unwrap();
        let info = projects::create(&projects_dir.to_string_lossy(), name, 1920, 1080, 30, 1).unwrap();
        projects::remember(&config, &info).unwrap();
        (root, config, info)
    }

    #[test]
    fn remove_from_recent_keeps_original_files() {
        let (_scratch, config, info) = setup("Keep files");
        projects::forget(&config, &info.path).unwrap();
        assert!(Path::new(&info.path).join("concat.json").is_file());
        assert!(projects::recents(&config).is_empty());
    }

    #[test]
    fn refuses_locked_project_without_changing_recent_or_files() {
        let (_scratch, config, info) = setup("Locked");
        let guard = crate::lock::ProjectLock::acquire(Path::new(&info.path), "api").unwrap();
        assert!(recycle(&config, &info.path, &info.name, None).is_err());
        assert!(Path::new(&info.path).join("concat.json").is_file());
        assert_eq!(projects::recents(&config).len(), 1);
        drop(guard);
    }

    #[test]
    fn missing_history_removal_preserves_present_projects_and_files() {
        let (scratch, config, present) = setup("Keep");
        let missing = projects::create(&scratch.path().join("my-projects").to_string_lossy(),
            "Missing", 1920, 1080, 30, 1).unwrap();
        projects::remember(&config, &missing).unwrap();
        fs::rename(&missing.path, scratch.path().join("moved")).unwrap();
        assert!(projects::forget_missing(&config, &present.path).is_err());
        projects::forget_missing(&config, &missing.path).unwrap();
        let cards = projects::recents(&config);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].info.path, present.path);
        assert!(Path::new(&present.path).join("concat.json").is_file());
        assert!(scratch.path().join("moved").join("concat.json").is_file());
    }

    #[test]
    fn rejects_missing_or_unlisted_and_mismatched_names() {
        let (_scratch, config, info) = setup("Real name");
        assert!(prepare(&config, &info.path, "Wrong name", None).is_err());
        assert!(prepare(&config, "/not-a-listed-project", "Real name", None).is_err());
        assert!(prepare(&config, &info.path, "Real name", Some(&info.path)).is_err());
        assert!(Path::new(&info.path).exists());
    }

    #[test]
    fn refuses_nested_projects_and_symlinks() {
        let (_scratch, config, info) = setup("Parent");
        let nested = projects::create(&info.path, "Child", 1080, 1920, 30, 1).unwrap();
        assert!(prepare(&config, &info.path, &info.name, None).is_err());
        assert!(Path::new(&nested.path).exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_input_inside_project_without_following_it() {
        use std::os::unix::fs::symlink;
        let (scratch, config, info) = setup("Linked");
        let external = scratch.path().join("outside.mov");
        fs::write(&external, b"original").unwrap();
        symlink(&external, Path::new(&info.path).join("external.mov")).unwrap();
        assert!(prepare(&config, &info.path, &info.name, None).is_err());
        assert_eq!(fs::read(&external).unwrap(), b"original");
    }

    #[test]
    fn blocks_other_project_using_shared_media() {
        let (scratch, config, info) = setup("Shared owner");
        let other = projects::create(
            &scratch.path().join("my-projects").to_string_lossy(),
            "Consumer", 1920, 1080, 30, 1
        ).unwrap();
        let shared = Path::new(&info.path).join("clip.mov");
        fs::write(&shared, b"original").unwrap();
        let mut doc = projects::read_document(&other.path).unwrap().unwrap();
        doc["media"] = serde_json::json!([{ "path": shared.to_string_lossy() }]);
        projects::save(&other.path, &doc).unwrap();
        assert!(prepare(&config, &info.path, &info.name, None).is_err());
        assert_eq!(fs::read(&shared).unwrap(), b"original");
    }

    #[test]
    fn accepts_external_media_refs_but_never_traverses_external_folders() {
        let (scratch, config, info) = setup("External refs");
        let external = scratch.path().join("external.mov");
        fs::write(&external, b"original").unwrap();
        let mut doc = projects::read_document(&info.path).unwrap().unwrap();
        doc["media"] = serde_json::json!([{ "path": external.to_string_lossy() }]);
        projects::save(&info.path, &doc).unwrap();
        assert!(prepare(&config, &info.path, &info.name, None).is_ok());
        assert_eq!(fs::read(&external).unwrap(), b"original");
    }

    #[test]
    fn refuses_missing_manifest_and_invalid_project() {
        let (_scratch, config, info) = setup("Missing");
        fs::remove_file(Path::new(&info.path).join("concat.json")).unwrap();
        assert!(prepare(&config, &info.path, &info.name, None).is_err());
        assert!(Path::new(&info.path).exists());
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_cannot_permanently_delete_as_fallback() {
        let (_scratch, config, info) = setup("No fallback");
        assert!(recycle(&config, &info.path, &info.name, None).is_err());
        assert!(Path::new(&info.path).exists());
        assert_eq!(projects::recents(&config).len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn windows_recycles_real_project_and_keeps_external_media() {
        let (scratch, config, info) = setup("日本語 — Recycle test");
        let outside = scratch.path().join("external.wav");
        fs::write(&outside, b"untouched").unwrap();
        recycle(&config, &info.path, &info.name, None).expect("Windows Recycle Bin");
        assert!(!Path::new(&info.path).exists());
        assert!(projects::recents(&config).is_empty());
        assert_eq!(fs::read(outside).unwrap(), b"untouched");
    }
    #[test]
    fn retries_only_transient_windows_sharing_or_lock_conflicts() {
        assert!(is_transient_recycle_conflict("Native Windows Recycle Bin failed: 0x80270028"));
        assert!(is_transient_recycle_conflict("Windows error 32: sharing violation"));
        assert!(is_transient_recycle_conflict("Windows error 33: lock violation"));
        assert!(!is_transient_recycle_conflict("0x80070005 access denied"));
        assert!(!is_transient_recycle_conflict("project manifest changed"));
    }

}
