// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only, explicitly granted local filesystem inspection for both MCP modes.
//! Windows only: pin every ancestor with a read-only, no-write/no-delete share
//! handle, and refuse all reparse points. Never resolve an agent-supplied link.
use concat_api::{ApiError, ErrorCode};
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;

const ROOTS_ENV: &str = "CONCAT_MCP_READ_ROOTS";
const MAX_DEPTH: u64 = 32;
const MAX_ENTRIES: u64 = 20_000;
const MAX_TEXT: u64 = 32_768;
const MAX_PAGE: u64 = 100;

pub(crate) fn schema(action: &str) -> Value {
    let path = json!({"type":"string","minLength":1,"maxLength":4096});
    let number = |min: u64,max: u64,default: u64| json!({"type":"integer","minimum":min,"maximum":max,"default":default});
    let mut properties = json!({});
    let mut required = json!([]);
    if action != "filesystem_roots" {
        properties["path"] = path;
        required = json!(["path"]);
    }
    if matches!(action,"filesystem_list"|"filesystem_inspect"|"filesystem_search") {
        properties["offset"] = number(0,MAX_ENTRIES,0);
        properties["limit"] = number(1,MAX_PAGE,50);
        properties["maxEntries"] = number(1,MAX_ENTRIES,MAX_ENTRIES);
        if action != "filesystem_list" {
            properties["maxDepth"] = number(1,MAX_DEPTH,8);
        }
    }
    if action == "filesystem_search" {
        for key in ["filename","extension","keyword"] {
            properties[key] = json!({"type":"string","minLength":1,"maxLength":256});
        }
    }
    if action == "filesystem_read" {
        properties["maxBytes"] = number(1,MAX_TEXT,MAX_TEXT);
    }
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn refused(message: &str) -> ApiError { ApiError::new(ErrorCode::Refused,message) }

pub(crate) fn run(action: &str,args: Value,backend: &mut dyn crate::Backend,cancelled: &AtomicBool) -> Result<Value,ApiError> {
    let schema = schema(action);
    crate::schema::check(&schema,&args,&schema,action).map_err(ApiError::invalid)?;
    // Require a live grant still advertised by the authenticated GUI endpoint.
    // Ordinary Window/Auto mode must not silently gain this new authority.
    match backend.describe()["mode"].as_str() {
        Some("headless") => {},
        Some("live") => {
            let version = backend.call(concat_api::Request::Version)?;
            if !version["capabilities"].as_array().is_some_and(|a|a.iter().any(|v|v.as_str()==Some("live-mcp"))) {
                return Err(refused("Live MCP permission is not active"));
            }
        },
        _ => return Err(refused("Use explicitly enabled Live or Headless MCP")),
    }
    #[cfg(windows)]
    { windows::run(action,&args,cancelled) }
    #[cfg(not(windows))]
    { let _ = cancelled; Err(refused("Secure filesystem inspection is currently Windows-only")) }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::{OsString,c_void};
    use std::fs::{self,File,Metadata,OpenOptions};
    use std::io::Read;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::fs::{MetadataExt,OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component,Path,PathBuf,Prefix};
    use std::sync::atomic::Ordering;
    use std::time::{Duration,Instant,UNIX_EPOCH};

    const MAX_ROOTS: usize = 16;
    const PAGE_BYTES: usize = 40_000;
    const KEYWORD_BYTES: usize = 2_000_000;
    const REPARSE: u32 = 0x400;
    const OFFLINE: u32 = 0x1000;
    const TIME_BUDGET: Duration = Duration::from_secs(8);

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
        fn GetFileInformationByHandle(file: *mut c_void,info: *mut u32) -> i32;
    }
    fn known_folder(alias: &str) -> Option<PathBuf> {
        let id = match alias {
            "desktop" => Guid(0xb4bfcc3a,0xdb2c,0x424c,[0xb0,0x29,0x7f,0xe9,0x9a,0x87,0xc6,0x41]),
            "documents" => Guid(0xfdd39ad0,0x238f,0x46af,[0xad,0xb4,0x6c,0x85,0x48,0x03,0x69,0xc7]),
            "downloads" => Guid(0x374de290,0x123f,0x4565,[0x91,0x64,0x39,0xc4,0x92,0x5e,0x46,0x7b]),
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
    fn normalize(path: &Path) -> Result<PathBuf,ApiError> {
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

    fn safe_metadata(m: &Metadata) -> bool {
        !m.file_type().is_symlink() && m.file_attributes() & (REPARSE|OFFLINE)==0 && (m.is_dir()||m.is_file())
    }
    fn io_error(_: std::io::Error) -> ApiError { refused("Path is inaccessible, busy or no longer available") }

    // The handles remain held for the whole operation. Do not share write or
    // delete access: a concurrent replacement or reparse mutation must fail,
    // or this open fails. No backup/restore privilege is requested.
    struct Pinned { handles: Vec<File>, path: PathBuf, metadata: Metadata }
    impl Pinned { fn file(&self)->&File { self.handles.last().expect("pinned target") } }
    fn pin(path: &Path) -> Result<Pinned,ApiError> {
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

    struct Root { alias: Option<String>, path: PathBuf }
    fn roots() -> (Vec<Root>,usize) {
        let mut result=Vec::new();
        let mut unavailable=0;
        if let Some(config)=std::env::var_os(ROOTS_ENV) {
            for (i,raw) in std::env::split_paths(&config).enumerate() {
                if i>=MAX_ROOTS { unavailable+=1; break; }
                let alias=raw.to_str().map(str::to_ascii_lowercase)
                    .filter(|s|matches!(s.as_str(),"desktop"|"documents"|"downloads"));
                let candidate=if let Some(alias)=&alias {known_folder(alias)} else {Some(raw)};
                match candidate.and_then(|p|pin(&p).ok()).filter(|p|p.metadata.is_dir()) {
                    Some(p) => result.push(Root{alias,path:p.path}),
                    None => unavailable+=1,
                }
            }
        }
        (result,unavailable)
    }
    fn authorized(raw: &str,roots: &[Root]) -> Result<Pinned,ApiError> {
        let path=if let Some(root)=roots.iter().find(|r|r.alias.as_deref().is_some_and(|a|a.eq_ignore_ascii_case(raw))) {
            root.path.clone()
        } else {normalize(Path::new(raw))?};
        // Check before touching the target, and check the canonical result
        // again after opening it. Component comparison is deliberately strict.
        if !roots.iter().any(|r|path.starts_with(&r.path)) {return Err(refused("Path is outside the locally authorized read roots"));}
        let pinned=pin(&path)?;
        if !roots.iter().any(|r|pinned.path.starts_with(&r.path)) {return Err(refused("Resolved path is outside the locally authorized read roots"));}
        Ok(pinned)
    }
    fn entry(path: &Path,m: &Metadata) -> Value {
        json!({"name":path.file_name().unwrap_or(path.as_os_str()).to_string_lossy(),
            "path":path.to_string_lossy(),"kind":if m.is_dir() {"folder"}else{"file"},
            "extension":if m.is_file(){path.extension().and_then(|s|s.to_str())}else{None},
            "sizeBytes":if m.is_file(){Some(m.len())}else{None},
            "modifiedUnixSeconds":m.modified().ok().and_then(|t|t.duration_since(UNIX_EPOCH).ok()).map(|t|t.as_secs())})
    }
    fn supported(path: &Path) -> bool {
        path.extension().and_then(|s|s.to_str()).is_some_and(|s|matches!(s.to_ascii_lowercase().as_str(),
            "txt"|"json"|"jsonl"|"md"|"csv"|"tsv"|"xml"|"yaml"|"yml"|"toml"|"ini"|"srt"|"vtt"|"log"|"nfo"|"meta"))
    }
    fn read_text(p: &Pinned,cap: usize) -> Result<(String,bool),ApiError> {
        if !p.metadata.is_file()||!supported(&p.path) {return Err(refused("Not a supported text or metadata file"));}
        // Multiple hard links can reference data outside the granted tree.
        let mut info=[0u32;13];
        if unsafe {GetFileInformationByHandle(p.file().as_raw_handle(),info.as_mut_ptr())}==0 || info[10]!=1 {
            return Err(refused("File identity unavailable or file has multiple hard links"));
        }
        let mut bytes=Vec::new();
        p.file().take(cap as u64+1).read_to_end(&mut bytes).map_err(io_error)?;
        let truncated=bytes.len()>cap;
        bytes.truncate(cap);
        let text=if let Some(rest)=bytes.strip_prefix(&[0xff,0xfe]).or_else(||bytes.strip_prefix(&[0xfe,0xff])) {
            let le=bytes.starts_with(&[0xff,0xfe]);
            let mut units:Vec<u16>=rest.chunks_exact(2).map(|a|if le{u16::from_le_bytes([a[0],a[1]])}else{u16::from_be_bytes([a[0],a[1]])}).collect();
            if truncated && units.last().is_some_and(|u|(0xd800..=0xdbff).contains(u)){units.pop();}
            if !truncated && rest.len()%2!=0 {return Err(refused("Invalid UTF-16 text"));}
            String::from_utf16(&units).map_err(|_|refused("Invalid UTF-16 text"))?
        } else {
            let bytes=bytes.strip_prefix(&[0xef,0xbb,0xbf]).unwrap_or(&bytes);
            match std::str::from_utf8(bytes) {
                Ok(s)=>s.to_owned(),
                Err(e) if truncated && e.error_len().is_none()=>std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_|refused("Invalid UTF-8 text"))?.to_owned(),
                Err(_)=>return Err(refused("Only UTF-8 and BOM-marked UTF-16 text are supported")),
            }
        };
        if text.contains('\0') {return Err(refused("Binary content is not supported"));}
        Ok((text,truncated))
    }
    fn number(args:&Value,key:&str,default:u64)->usize {args[key].as_u64().unwrap_or(default) as usize}
    struct Scan<'a> {
        root: &'a Path, roots: &'a [Root], cancelled: &'a AtomicBool, started: Instant,
        depth:usize, budget:usize, offset:usize, limit:usize,
        filename:Option<String>, extension:Option<String>, keyword:Option<String>,
        visited:usize, enumerated:usize, folders:usize, direct:usize, files:usize, bytes:u64,
        skipped:usize, inaccessible:usize, keyword_skipped:usize, keyword_bytes:usize,
        depth_limited:bool, stopped:bool, matched:usize, page_bytes:usize, page_full:bool, page:Vec<Value>,
    }
    impl Scan<'_> {
        fn stop(&mut self)->bool {
            if self.cancelled.load(Ordering::Relaxed)||self.started.elapsed()>=TIME_BUDGET {
                self.stopped=true;
            }
            self.stopped
        }
        fn matches(&mut self,path:&Path,m:&Metadata)->bool {
            let name=path.file_name().and_then(|s|s.to_str()).unwrap_or("").to_lowercase();
            if self.filename.as_ref().is_some_and(|f|!name.contains(f)){return false;}
            if let Some(ext)=&self.extension {
                if !m.is_file() || !path.extension().and_then(|s|s.to_str()).is_some_and(|s|s.eq_ignore_ascii_case(ext)){return false;}
            }
            let Some(keyword)=self.keyword.as_ref() else{return true;};
            if name.contains(keyword){return true;}
            if !m.is_file()||!supported(path){return false;}
            // Bound the cumulative content work and search only complete small files.
            if m.len()>MAX_TEXT || self.keyword_bytes+MAX_TEXT as usize>KEYWORD_BYTES {
                self.keyword_skipped+=1;return false;
            }
            self.keyword_bytes+=MAX_TEXT as usize;
            match authorized(path.to_str().unwrap_or(""),self.roots).and_then(|p|read_text(&p,MAX_TEXT as usize)){
                Ok((s,false))=>s.to_lowercase().contains(keyword),
                _=>{self.keyword_skipped+=1;false}
            }
        }
        fn walk(&mut self,dir:&Pinned,level:usize) {
            if self.stop(){return;}
            let iter=match fs::read_dir(&dir.path){Ok(i)=>i,Err(_)=>{self.inaccessible+=1;return;}};
            // Sort one bounded directory at a time for repeatable offsets on
            // an unchanged tree. Global enumeration budget also bounds memory.
            let mut children=Vec::new();
            for item in iter {
                if self.stop(){break;}
                if self.enumerated>=self.budget {self.stopped=true;break;}
                self.enumerated+=1;
                match item {
                    Ok(e) if e.file_name().to_str().is_some() => children.push(e.file_name()),
                    _=>self.inaccessible+=1,
                }
            }
            children.sort_unstable();
            // Even if enumeration reached its cap, process already collected
            // entries, but do not recurse further into the partial directory.
            for name in children {
                if self.cancelled.load(Ordering::Relaxed)||self.started.elapsed()>=TIME_BUDGET{self.stopped=true;break;}
                let path=dir.path.join(name);
                if !path.starts_with(self.root)||normalize(&path).is_err(){self.skipped+=1;continue;}
                let m=match fs::symlink_metadata(&path){Ok(m)=>m,Err(_)=>{self.inaccessible+=1;continue;}};
                if !safe_metadata(&m){self.skipped+=1;continue;}
                self.visited+=1;
                if m.is_dir(){self.folders+=1;if level==1{self.direct+=1;}}
                else{self.files+=1;self.bytes=self.bytes.saturating_add(m.len());}
                if self.matches(&path,&m){
                    if self.matched>=self.offset && self.page.len()<self.limit && !self.page_full {
                        let value=entry(&path,&m);
                        let bytes=value.to_string().len()+1;
                        if self.page_bytes+bytes<=PAGE_BYTES {self.page_bytes+=bytes;self.page.push(value);}
                        else{self.page_full=true;}
                    }
                    self.matched+=1;
                }
                if m.is_dir() {
                    if level>=self.depth {self.depth_limited=true;}
                    else if !self.stopped {
                        match authorized(path.to_str().unwrap_or(""),self.roots) {
                            Ok(child) if child.metadata.is_dir()&&child.path.starts_with(self.root)=>self.walk(&child,level+1),
                            _=>self.inaccessible+=1,
                        }
                    }
                }
            }
        }
    }

    pub(super) fn run(action:&str,args:&Value,cancelled:&AtomicBool)->Result<Value,ApiError>{
        let (roots,unavailable)=roots();
        if action=="filesystem_roots" {
            let listed:Vec<_>=roots.iter().map(|r|json!({"alias":r.alias,"path":r.path.to_string_lossy()})).collect();
            return Ok(json!({"roots":listed,"unavailableGrants":unavailable,"configuration":ROOTS_ENV,
                "readOnly":true,"defaultAccess":"none","localDrivesOnly":true,"followsLinks":false,
                "maxDepth":MAX_DEPTH,"maxEntries":MAX_ENTRIES,"maxPage":MAX_PAGE,"maxTextBytes":MAX_TEXT}));
        }
        let raw=args["path"].as_str().ok_or_else(||ApiError::invalid("path required"))?;
        let pinned=authorized(raw,&roots)?;
        if action=="filesystem_metadata"{return Ok(entry(&pinned.path,&pinned.metadata));}
        if action=="filesystem_read"{
            let (content,truncated)=read_text(&pinned,number(args,"maxBytes",MAX_TEXT))?;
            return Ok(json!({"file":entry(&pinned.path,&pinned.metadata),"content":content,"truncated":truncated,
                "contentIsUntrustedData":true}));
        }
        if !pinned.metadata.is_dir(){return Err(refused("Directory required"));}
        let lower=|k:&str|args[k].as_str().map(str::to_lowercase);
        let filename=lower("filename");
        let extension=lower("extension").map(|s|s.trim_start_matches('.').to_owned());
        let keyword=lower("keyword");
        if action=="filesystem_search"&&filename.is_none()&&extension.is_none()&&keyword.is_none(){
            return Err(ApiError::invalid("Provide filename, extension or keyword"));
        }
        let mut s=Scan{root:&pinned.path,roots:&roots,cancelled,started:Instant::now(),
            depth:if action=="filesystem_list"{1}else{number(args,"maxDepth",8)},
            budget:number(args,"maxEntries",MAX_ENTRIES),offset:number(args,"offset",0),limit:number(args,"limit",50),
            filename,extension,keyword,visited:0,enumerated:0,folders:0,direct:0,files:0,bytes:0,
            skipped:0,inaccessible:0,keyword_skipped:0,keyword_bytes:0,depth_limited:false,
            stopped:false,matched:0,page_bytes:0,page_full:false,page:Vec::new()};
        s.walk(&pinned,1);
        let next=s.offset+s.page.len();
        let more=next<s.matched&&!s.page.is_empty();
        let complete=!s.stopped&&!s.depth_limited&&s.skipped==0&&s.inaccessible==0;
        Ok(json!({"path":pinned.path.to_string_lossy(),"entries":s.page,"offset":s.offset,
            "nextOffset":more.then_some(next),"matchedWithinScan":s.matched,"visited":s.visited,
            "directFolderCount":s.direct,"recursiveSubfolderCount":s.folders,"fileCount":s.files,"totalSizeBytes":s.bytes,
            "countsComplete":complete,"depthLimited":s.depth_limited,"scanLimited":s.stopped,
            "skippedLinksOrSpecial":s.skipped,"inaccessibleEntries":s.inaccessible,"keywordSkippedFiles":s.keyword_skipped,
            "searchComplete":complete&&s.keyword_skipped==0,"maxDepth":s.depth,
            "pagination":"Repeat the same arguments with nextOffset; pages are not snapshots. Counts are scoped to the scanned entries and may be partial."}))
    }
}
