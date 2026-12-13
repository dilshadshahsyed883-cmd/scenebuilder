// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared local workspace boundary for GUI, Live and Headless MCP.
use std::ffi::{OsString,c_void};
use std::fs::{self,File,Metadata,OpenOptions};
use std::io::{Read,Write,Seek,SeekFrom};
use std::os::windows::ffi::{OsStringExt,OsStrExt};
use std::os::windows::fs::{MetadataExt,OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component,Path,PathBuf,Prefix};
use std::sync::atomic::{AtomicU64,Ordering,AtomicBool};
use sha2::{Digest,Sha256};

const REPARSE:u32=0x400;
const OFFLINE:u32=0x1000;
fn refused(message:&str)->String {message.into()}
    #[repr(C)]
    struct Guid(u32,u16,u16,[u8;8]);
    #[link(name="shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(id: *const Guid,flags: u32,token: *mut c_void,path: *mut *mut u16) -> i32;
    }
    #[link(name="ole32")]
    unsafe extern "system" { fn CoTaskMemFree(ptr: *mut c_void); }
    #[link(name="kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
        pub fn GetFileInformationByHandle(file: *mut c_void,info: *mut u32) -> i32;
        fn SetFileInformationByHandle(file: *mut c_void, class: i32, info: *mut c_void, bytes: u32) -> i32;
    }
    pub fn known_folder(alias: &str) -> Option<PathBuf> {
        let id = match alias {
            "desktop" => Guid(0xb4bfcc3a,0xdb2c,0x424c,[0xb0,0x29,0x7f,0xe9,0x9a,0x87,0xc6,0x41]),
            _ => return None,
        };
        let mut raw = std::ptr::null_mut();
        // DONT_VERIFY resolves the configured known folder without creating it.
        let hr = unsafe { SHGetKnownFolderPath(&id,0x4000,std::ptr::null_mut(),&mut raw) };
        if raw.is_null() { return None; }
        let path = if hr >= 0 {
            let mut n = 0;
            // SAFETY: Shell returns a NUL-terminated CoTaskMem string.
            unsafe {
                while n < 32768 && *raw.add(n) != 0 { n += 1; }
                (n < 32768).then(||PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw,n))))
            }
        } else { None };
        unsafe { CoTaskMemFree(raw.cast()); }
        path
    }

    // Only local drive-letter paths; never UNC, devices, ADS, drive-relative
    // paths or parent traversal. Use verbatim syntax to avoid Win32 aliasing.
    pub fn normalize(path: &Path) -> Result<PathBuf,String> {
        let mut parts = path.components();
        let disk = match parts.next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::Disk(d)|Prefix::VerbatimDisk(d) => d,
                _ => return Err(refused("Only local drive-letter paths are supported")),
            },
            _ => return Err(refused("An absolute local drive path is required")),
        };
        if !matches!(parts.next(),Some(Component::RootDir)) { return Err(refused("An absolute local drive path is required")); }
        let drive = format!("{}:\\",disk as char);
        let wide: Vec<u16> = drive.encode_utf16().chain(std::iter::once(0)).collect();
        if !matches!(unsafe {GetDriveTypeW(wide.as_ptr())},2|3|5|6) {
            return Err(refused("Network and unavailable drives are not supported"));
        }
        let mut out = PathBuf::from(format!("\\\\?\\{}:\\",disk as char));
        for part in parts {
            let Component::Normal(name) = part else { return Err(refused("Parent traversal and relative components are refused")); };
            let s = name.to_str().ok_or_else(||refused("Non-Unicode path"))?;
            if s.is_empty() || s=="." || s==".." || s.ends_with(['.',' ']) ||
                s.chars().any(|c| c.is_control() || matches!(c,':'|'\\'|'/'|'*'|'?'|'"'|'<'|'>'|'|')) {
                return Err(refused("Unsafe path component"));
            }
            let stem=s.split('.').next().unwrap_or("").to_ascii_uppercase();
            if matches!(stem.as_str(),"CON"|"PRN"|"AUX"|"NUL"|"CONIN$"|"CONOUT$") ||
                ((stem.starts_with("COM")||stem.starts_with("LPT")) && stem.chars().count()==4) {
                return Err(refused("Device names are refused"));
            }
            out.push(name);
        }
        if out.as_os_str().len()>4096 { return Err(refused("Path exceeds inspection limit")); }
        Ok(out)
    }

    pub fn safe_metadata(m: &Metadata) -> bool {
        !m.file_type().is_symlink() && m.file_attributes() & (REPARSE|OFFLINE)==0 && (m.is_dir()||m.is_file())
    }
    pub fn io_error(e: std::io::Error) -> String {
    match e.raw_os_error() {
        Some(32) => "Windows sharing violation (error 32): another open handle does not allow the access required by this operation. Close the application or preview using the file or folder, then retry.".to_owned(),
        Some(33) => "Windows lock violation (error 33): another process has a conflicting file lock. Close the application using the file, then retry.".to_owned(),
        _ => format!("Filesystem operation failed (Windows error {:?}): {}", e.raw_os_error(), e),
    }
}

    // The handles remain held for the whole operation. Do not share write or
    // delete access: a concurrent replacement or reparse mutation must fail,
    // or this open fails. No backup/restore privilege is requested.
    pub struct Pinned { handles: Vec<File>, pub path: PathBuf, pub metadata: Metadata }
    impl Pinned {
        pub fn file(&self)->&File { self.handles.last().expect("pinned target") }
        fn into_file(mut self)->File { self.handles.pop().expect("pinned target") }
    }
    pub fn pin(path: &Path) -> Result<Pinned,String> {
        let path=normalize(path)?;
        let mut chain: Vec<&Path> = path.ancestors().filter(|p|p.has_root()).collect();
        chain.reverse();
        let mut handles=Vec::with_capacity(chain.len());
        let mut final_metadata=None;
        for (i,p) in chain.iter().enumerate() {
            // BACKUP_SEMANTICS permits directory handles (not ACL bypass);
            // OPEN_REPARSE_POINT opens the link itself rather than its target.
            let file=OpenOptions::new().read(true).share_mode(1).custom_flags(0x02000000|0x00200000)
                .open(p).map_err(io_error)?;
            let m=file.metadata().map_err(io_error)?;
            if !safe_metadata(&m) || (i+1<chain.len() && !m.is_dir()) {
                return Err(refused("Symbolic links, junctions, offline placeholders and special files are refused"));
            }
            handles.push(file);
            final_metadata=Some(m);
        }
        let metadata=final_metadata.ok_or_else(||refused("Invalid path"))?;
        let canonical=normalize(&fs::canonicalize(&path).map_err(io_error)?)?;
        Ok(Pinned{handles,path:canonical,metadata})
    }

    // Pin the source path while opening its DELETE-capable handle. The
    // target file is opened only once, so the read-only pin cannot conflict
    // with the handle that performs the rename.
    fn pin_for_move(path:&Path)->Result<Pinned,String>{
        let path=normalize(path)?;
        let mut chain:Vec<&Path>=path.ancestors().filter(|p|p.has_root()).collect();
        chain.reverse();
        let mut handles=Vec::with_capacity(chain.len());
        let mut final_metadata=None;
        for (i,p) in chain.iter().enumerate(){
            let last=i+1==chain.len();
            let file=if last{
                OpenOptions::new().access_mode(0x80010000).share_mode(1)
                    .custom_flags(0x02000000|0x00200000).open(p).map_err(|error| match error.raw_os_error() {
                        Some(32) => format!(
                            "Windows sharing violation (error 32) while opening {} for DELETE access. Another process has the source open without FILE_SHARE_DELETE; close that handle and retry.",
                            p.display()
                        ),
                        Some(33) => format!(
                            "Windows lock violation (error 33) while opening {} for DELETE access. Release the file lock and retry.",
                            p.display()
                        ),
                        _ => io_error(error),
                    })?
            }else{
                OpenOptions::new().read(true).share_mode(1)
                    .custom_flags(0x02000000|0x00200000).open(p).map_err(io_error)?
            };
            let metadata=file.metadata().map_err(io_error)?;
            if !safe_metadata(&metadata)||(i+1<chain.len()&&!metadata.is_dir())||(last&&!metadata.is_file()){
                return Err(refused("Move requires a regular file with no symbolic-link or reparse-point ancestors"));
            }
            handles.push(file);
            final_metadata=Some(metadata);
        }
        let metadata=final_metadata.ok_or_else(||refused("Invalid move source"))?;
        let canonical=normalize(&fs::canonicalize(&path).map_err(io_error)?)?;
        Ok(Pinned{handles,path:canonical,metadata})
    }

    // The final directory handle permits the rename/create operation. Its
    // parent remains pinned read-only, so the directory itself cannot be
    // swapped or moved outside the authorized workspace during the operation.
    fn pin_parent(path:&Path)->Result<Pinned,String>{
        let path=normalize(path)?;
        let mut chain:Vec<&Path>=path.ancestors().filter(|p|p.has_root()).collect();
        chain.reverse();
        let mut handles=Vec::with_capacity(chain.len());
        let mut final_metadata=None;
        for (i,p) in chain.iter().enumerate(){
            let last=i+1==chain.len();
            // FILE_RENAME_INFO uses RootDirectory for a relative target
            // open. Windows performs that open with FILE_WRITE_DATA |
            // SYNCHRONIZE, so pin RootDirectory with only FILE_TRAVERSE |
            // FILE_READ_ATTRIBUTES and share read/write (not delete). This
            // avoids a self-conflicting directory open while preventing the
            // authorized destination directory from being moved or removed.
            let file=if last {
                OpenOptions::new().access_mode(0x000000A0).share_mode(3)
                    .custom_flags(0x02000000|0x00200000).open(p).map_err(io_error)?
            } else {
                OpenOptions::new().read(true).share_mode(1)
                    .custom_flags(0x02000000|0x00200000).open(p).map_err(io_error)?
            };
            let metadata=file.metadata().map_err(io_error)?;
            if !safe_metadata(&metadata)||(i+1<chain.len()&&!metadata.is_dir()){
                return Err(refused("Symbolic links, junctions, offline placeholders and special files are refused"));
            }
            handles.push(file);
            final_metadata=Some(metadata);
        }
        let metadata=final_metadata.ok_or_else(||refused("Invalid destination parent"))?;
        let canonical=normalize(&fs::canonicalize(&path).map_err(io_error)?)?;
        Ok(Pinned{handles,path:canonical,metadata})
    }


pub fn workspace_root()->Result<Pinned,String>{
    let p=known_folder("desktop").ok_or("Windows Desktop is unavailable")?;
    let p=pin(&p.join("Scene builder"))?;
    if !p.metadata.is_dir(){return Err(refused("Workspace must be a directory"));}
    Ok(p)
}
pub fn scoped_path(root:&Path,raw:&str)->Result<PathBuf,String>{
    let raw=raw.replace('/',"\\");
    let path=if raw.eq_ignore_ascii_case("scenebuilder"){root.to_owned()}
    else if let Some((alias,rest))=raw.split_once('\\'){
        if alias.eq_ignore_ascii_case("scenebuilder"){
            // Appending only validated normal components prevents rooted aliases
            // from replacing the grant, even before the boundary check.
            let relative=Path::new(rest);
            if relative.components().any(|c|!matches!(c,Component::Normal(_))){
                return Err(refused("Unsafe relative workspace path"));
            }
            root.join(relative)
        }else{PathBuf::from(raw)}
    }else{PathBuf::from(raw)};
    let path=normalize(&path)?;
    if !path.starts_with(root){return Err(refused("Path is outside SceneBuilder workspace"));}
    Ok(path)
}
fn parent(root:&Path,path:&Path)->Result<Pinned,String>{
    if path==root||!path.starts_with(root){return Err(refused("Workspace root cannot be changed"));}
    let p=pin_parent(path.parent().ok_or("Missing parent")?)?;
    if !p.metadata.is_dir()||!p.path.starts_with(root){return Err(refused("Unsafe destination parent"));}
    Ok(p)
}
pub fn scoped_pin(root:&Path,raw:&str)->Result<Pinned,String>{
    let p=pin(&scoped_path(root,raw)?)?;
    if !p.path.starts_with(root){return Err(refused("Resolved path is outside workspace"));}
    Ok(p)
}
pub fn one_link(file:&File)->Result<(),String>{
    let mut info=[0u32;13];
    if unsafe{GetFileInformationByHandle(file.as_raw_handle(),info.as_mut_ptr())}==0||info[10]!=1{
        return Err(refused("File identity unavailable or multiple hard links"));
    } Ok(())
}
pub fn hash(file:&File,cancel:&AtomicBool)->Result<String,String>{
    one_link(file)?;
    let mut f=file;
    f.seek(SeekFrom::Start(0)).map_err(io_error)?;
    let mut h=Sha256::new();
    let mut buf=vec![0u8;256*1024];
    loop {
        if cancel.load(Ordering::Relaxed){return Err(refused("Filesystem operation cancelled"));}
        let n=f.read(&mut buf).map_err(io_error)?;
        if n==0{break;}h.update(&buf[..n]);
    }
    Ok(format!("{:x}",h.finalize()))
}
fn token()->String{
    static NEXT:AtomicU64=AtomicU64::new(1);
    format!("{}-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos(),NEXT.fetch_add(1,Ordering::Relaxed))
}
// Rename the opened file itself, never a path that might have been swapped
// after authorization. The destination parent and its ancestors stay pinned.
#[repr(C)]
struct RenameInfo{replace:u32,root:*mut c_void,len:u32,name:[u16;1]}
#[derive(Clone, Copy)]
enum RenamePurpose {
    Publish,
    Move,
}

fn rename_handle(
    file:&File,
    destination_parent:&Pinned,
    destination:&Path,
    replace:bool,
    purpose:RenamePurpose,
)->Result<(),String>{
    // Keep the destination parent and ancestors pinned, then pass the
    // canonical absolute target with RootDirectory=NULL. The source itself is
    // still renamed through its already-open DELETE-capable file handle.
    if destination.parent()!=Some(destination_parent.path.as_path()) {
        return Err(refused("Destination is not inside the pinned workspace directory"));
    }
    // Use the documented fully-qualified-name form with a NULL RootDirectory.
    // The destination parent and its ancestors remain pinned for this operation,
    // so the absolute path cannot be redirected by a concurrent directory swap.
    let name:Vec<u16>=destination.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    if name.len()<=1 || name.len()>2048 || name.iter().take(name.len()-1).any(|unit|*unit==0) {
        return Err(refused("Destination filename is invalid or too long"));
    }
    // FILE_RENAME_INFO carries the canonical target path while the pinned
    // source and destination handles preserve the authorization boundary.
    // Retry only transient sharing/lock violations; never switch to a
    // path-based rename, overwrite, or weaker authorization path.
    let off=std::mem::offset_of!(RenameInfo,name);
    let file_name_bytes=(name.len()-1)*std::mem::size_of::<u16>();
    // Windows validates FILE_INFORMATION_LENGTH against sizeof(FILE_RENAME_INFO)
    // plus FileNameLength (the fixed struct includes one WCHAR and tail padding).
    // Keep the NUL terminator in the copied buffer, but do not count it in
    // FileNameLength.
    let bytes=(std::mem::size_of::<RenameInfo>()+file_name_bytes)
        .max(off+name.len()*std::mem::size_of::<u16>());
    let mut storage=vec![0usize;bytes.div_ceil(std::mem::size_of::<usize>())];
    let info=storage.as_mut_ptr().cast::<RenameInfo>();
    unsafe{
        (*info).replace=u32::from(replace);
        (*info).root=std::ptr::null_mut();
        (*info).len=((name.len()-1)*std::mem::size_of::<u16>()) as u32;
        std::ptr::copy_nonoverlapping(name.as_ptr(),std::ptr::addr_of_mut!((*info).name).cast::<u16>(),name.len());
    }

    // File watchers and preview processes can briefly hold a file while
    // processing a change notification. Give those transient handles a
    // short bounded window to close, then fail with a stage-specific reason.
    const RETRY_DELAYS_MS:[u64;6]=[50,125,300,600,1000,1500];
    for attempt in 0..=RETRY_DELAYS_MS.len() {
        let renamed=unsafe {
            SetFileInformationByHandle(file.as_raw_handle(),3,info.cast(),bytes as u32)
        };
        if renamed!=0 {
            return Ok(());
        }
        let error=std::io::Error::last_os_error();
        let code=error.raw_os_error();
        if matches!(code,Some(32)|Some(33)) && attempt<RETRY_DELAYS_MS.len() {
            std::thread::sleep(std::time::Duration::from_millis(RETRY_DELAYS_MS[attempt]));
            continue;
        }

        let detail=match (purpose,code) {
            (RenamePurpose::Publish,Some(32)) =>
                format!("Windows sharing violation (error 32) persisted while publishing the new file {}. This operation owns the single temporary-file handle; a competing handle or filesystem filter is blocking the rename. The destination was not overwritten. Release the file watcher/preview lock and retry.",destination.display()),
            (RenamePurpose::Move,Some(32)) =>
                format!("Windows sharing violation (error 32) persisted while moving the source to {}. This operation holds one DELETE-capable source handle and releases its ancestor handles before rename; another open handle or filesystem filter is blocking the move. Close the application or preview holding the source and retry.",destination.display()),
            (_,Some(33)) =>
                format!("Windows lock violation (error 33) persisted while publishing or moving {}. Release the conflicting file lock and retry.",destination.display()),
            _ => io_error(error),
        };
        return Err(format!("SetFileInformationByHandle(FileRenameInfo): {detail}"));
    }
    Err("SetFileInformationByHandle(FileRenameInfo) failed after bounded sharing-violation retries".to_owned())
}
struct Temp{file:File,committed:bool}
impl Drop for Temp{
    fn drop(&mut self){
        if !self.committed{
            let mut disposition=1u8;
            // Only the private, create-new temporary handle is ever disposed.
            unsafe{SetFileInformationByHandle(self.file.as_raw_handle(),4,(&mut disposition as *mut u8).cast(),1);}
        }
    }
}
fn publish(parent:&Pinned,dest:&Path,source:&mut dyn Read,replace:bool,cancel:&AtomicBool)->Result<(u64,String),String>{
    if let Ok(m)=fs::symlink_metadata(dest){
        if !replace{return Err(refused("Destination already exists; no overwrite"));}
        if !safe_metadata(&m)||!m.is_file(){return Err(refused("Unsafe existing destination"));}
        let existing=pin(dest)?;
        one_link(existing.file())?;
    }
    let tmp=parent.path.join(format!(".scenebuilder-{}.tmp",token()));
    let file=OpenOptions::new().read(true).write(true).access_mode(0xC0010000).share_mode(1)
        .create_new(true).custom_flags(0x00200000).open(&tmp).map_err(io_error)?;
    let mut temp=Temp{file,committed:false};
    let mut h=Sha256::new();
    let mut size=0u64;
    let mut buf=vec![0u8;256*1024];
    loop{
        if cancel.load(Ordering::Relaxed){return Err(refused("Filesystem operation cancelled"));}
        let n=source.read(&mut buf).map_err(io_error)?;
        if n==0{break;}
        temp.file.write_all(&buf[..n]).map_err(io_error)?;
        h.update(&buf[..n]);size+=n as u64;
    }
    temp.file.sync_all().map_err(io_error)?;
    let digest=format!("{:x}",h.finalize());
    if hash(&temp.file,cancel)?!=digest{return Err(refused("Copy verification failed"));}
    if cancel.load(Ordering::Relaxed){return Err(refused("Filesystem operation cancelled"));}
    rename_handle(&temp.file,parent,dest,replace,RenamePurpose::Publish)?;
    temp.committed=true;
    Ok((size,digest))
}
pub fn mkdir(root:&Path,raw:&str)->Result<PathBuf,String>{
    let dest=scoped_path(root,raw)?;
    let _parent=parent(root,&dest)?;
    match fs::create_dir(&dest){
        Ok(())=>{},
        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},
        Err(e)=>return Err(io_error(e)),
    }
    let p=pin(&dest)?;
    if !p.metadata.is_dir()||!p.path.starts_with(root){return Err(refused("Destination is not an authorized directory"));}
    Ok(p.path)
}
pub fn copy(root:&Path,src:&str,dst:&str,cancel:&AtomicBool)->Result<(u64,String),String>{
    let src=scoped_pin(root,src)?;
    if !src.metadata.is_file(){return Err(refused("Copy requires a regular file"));}
    one_link(src.file())?;
    let dst=scoped_path(root,dst)?;
    let mut f=src.file().try_clone().map_err(io_error)?;
    drop(src);
    let p=parent(root,&dst)?;
    publish(&p,&dst,&mut f,false,cancel)
}
pub fn write(root:&Path,dst:&str,content:&str,cancel:&AtomicBool)->Result<(u64,String),String>{
    let dst=scoped_path(root,dst)?;
    let p=parent(root,&dst)?;
    publish(&p,&dst,&mut content.as_bytes(),false,cancel)
}
pub fn move_file(root:&Path,src:&str,dst:&str)->Result<(),String>{
    let src=scoped_path(root,src)?;
    let dst=scoped_path(root,dst)?;
    let source=pin_for_move(&src)?;
    if !source.metadata.is_file()||!source.path.starts_with(root){
        return Err(refused("Move requires a regular file inside the authorized workspace"));
    }
    one_link(source.file())?;
    // Project manifests and live project locks must use the existing project
    // lifecycle tools, not generic file mutation.
    let name=source.path.file_name().and_then(|n|n.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(name.as_str(),"concat.json"|"wolfcut.json"|".concat.lock"){
        return Err(refused("Use the project lifecycle tools for project manifests and locks"));
    }
    // Keep the exact opened source file, but release its ancestor directory
    // handles before opening the destination parent for mutation.
    let file=source.into_file();
    let dst_parent=parent(root,&dst)?;
    rename_handle(&file,&dst_parent,&dst,false,RenamePurpose::Move)
}
pub fn trash(root:&Path,src:&str)->Result<PathBuf,String>{
    let source=scoped_path(root,src)?;
    let trash=mkdir(root,"scenebuilder/Trash").map_err(|e|format!("Prepare workspace Trash: {e}"))?;
    if source.starts_with(&trash){return Err(refused("Already in workspace Trash; no permanent delete is offered"));}
    let name=source.file_name().and_then(|n|n.to_str()).ok_or("Invalid filename")?;
    let dest=trash.join(format!("{}-{}",token(),name));
    move_file(root,src,dest.to_str().ok_or("Invalid destination")?)?;
    Ok(dest)
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::atomic::AtomicBool;

    fn test_root(label: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!(
            "scenebuilder-workspace-{label}-{}-{stamp}", std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        // Resolve the runner's temp-directory junction before pinning it;
        // pin_parent canonicalizes the parent and enforces the same root.
        let canonical = fs::canonicalize(&root).unwrap();
        normalize(&canonical).unwrap()
    }

    #[test]
    fn write_publishes_verified_file_and_never_overwrites() {
        let root = test_root("write");
        let cancel = AtomicBool::new(false);
        let target = root.join("new.txt");
        let target_path = target.to_str().unwrap();
        let (size, digest) = write(&root, target_path, "verified payload", &cancel).unwrap();
        assert_eq!(size, "verified payload".len() as u64);
        assert_eq!(digest, format!("{:x}", Sha256::digest(b"verified payload")));
        assert_eq!(fs::read(&target).unwrap(), b"verified payload");
        let second = write(&root, target_path, "replacement", &cancel);
        assert!(second.is_err(), "generic filesystem writes must not overwrite existing files");
        assert_eq!(fs::read(root.join("new.txt")).unwrap(), b"verified payload");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_reports_sharing_violation_without_losing_source_then_retries() {
        let root = test_root("move");
        let source = root.join("source.txt");
        let destination = root.join("destination.txt");
        fs::write(&source, b"source remains recoverable").unwrap();

        // Deliberately deny FILE_SHARE_DELETE as a preview/file watcher can.
        let blocker = OpenOptions::new().read(true).share_mode(1).open(&source).unwrap();
        let source_path = source.to_str().unwrap();
        let destination_path = destination.to_str().unwrap();
        let error = move_file(&root, source_path, destination_path).unwrap_err();
        assert!(error.contains("error 32"), "expected actionable Windows sharing error, got: {error}");
        assert!(source.exists());
        assert!(!destination.exists());
        drop(blocker);

        move_file(&root, source_path, destination_path).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"source remains recoverable");
        fs::remove_dir_all(root).unwrap();
    }
}
