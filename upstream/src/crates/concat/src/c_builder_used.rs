// SPDX-License-Identifier: AGPL-3.0-or-later
//! Transactional library-local used-media moves with recovery.
#![allow(missing_docs, dead_code)]
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

const JOURNAL: &str = ".concat-cbuilder-used.json";
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub original: PathBuf,
    pub relocated: PathBuf,
    pub size: u64,
    pub modified_ns: u64,
    pub sha256: String,
    pub project: PathBuf,
}
#[derive(Default, Debug)]
pub struct RelocationReport { pub entries: Vec<Entry>, pub compatibility_links: usize, pub already_archived: usize }
#[derive(Default, Debug)]
pub struct RecoveryReport { pub committed: usize, pub rolled_back: usize }
#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    project: PathBuf,
    before_sha: String,
    after_sha: String,
    entries: Vec<Entry>,
    #[serde(default)] moved: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct Journal {
    #[serde(default)] version: u32,
    #[serde(default)] committed: BTreeMap<PathBuf, Entry>,
    #[serde(default)] pending: Option<Pending>,
}
fn error(e: impl std::fmt::Display) -> String { e.to_string() }
fn stamp(path: &Path) -> Result<(u64,u64),String> {
    let m=fs::symlink_metadata(path).map_err(error)?;
    if !m.is_file() || m.file_type().is_symlink() {return Err(format!("Media must be a regular file: {}",path.display()));}
    let ns=m.modified().map_err(error)?.duration_since(UNIX_EPOCH).map_err(error)?.as_nanos();
    Ok((m.len(),u64::try_from(ns).map_err(error)?))
}
fn hash(path:&Path,cancel:&AtomicBool)->Result<String,String> {
    let mut file=File::open(path).map_err(error)?;let mut digest=Sha256::new();let mut bytes=[0u8;128*1024];
    loop {check_cancel(cancel)?;let n=file.read(&mut bytes).map_err(error)?;if n==0{break;}digest.update(&bytes[..n]);}
    Ok(format!("{:x}",digest.finalize()))
}
fn hash_bytes(bytes:&[u8])->String {format!("{:x}",Sha256::digest(bytes))}
fn check_cancel(cancel:&AtomicBool)->Result<(),String>{if cancel.load(Ordering::Relaxed){Err("C Builder generation cancelled; original media preserved".into())}else{Ok(())}}
fn lock(root:&Path)->Result<File,String>{
    let path=root.join(".concat-cbuilder-used.lock");
    if path.is_symlink(){return Err("Used-media lock cannot be a symlink".into());}
    let file=OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path).map_err(error)?;
    file.try_lock().map_err(|_|"Another C Builder operation is using this library".to_owned())?;Ok(file)
}
fn backup(path:&Path)->PathBuf {path.with_extension("cb-used-backup")}
fn pending_file(path:&Path)->PathBuf {path.with_extension("cb-used-pending")}
/// A Windows-compatible atomic replace; an interrupted replacement has a recoverable backup.
fn replace(path:&Path,bytes:&[u8])->Result<(),String>{
    if path.is_symlink(){return Err(format!("Refusing symbolic-link state: {}",path.display()));}
    let temp=pending_file(path);let saved=backup(path);
    if temp.exists() || saved.exists(){return Err(format!("Recovery state exists for {}",path.display()));}
    let mut f=OpenOptions::new().write(true).create_new(true).open(&temp).map_err(error)?;
    if let Err(e)=f.write_all(bytes).and_then(|_|f.sync_all()){let _=fs::remove_file(&temp);return Err(error(e));}drop(f);
    let existed=path.exists();
    if existed {if let Err(e)=fs::rename(path,&saved){let _=fs::remove_file(&temp);return Err(error(e));}}
    if let Err(e)=fs::rename(&temp,path){if existed{let _=fs::rename(&saved,path);}let _=fs::remove_file(&temp);return Err(error(e));}
    if existed {fs::remove_file(saved).map_err(error)?;}
    #[cfg(unix)] {let _=File::open(path.parent().unwrap_or(Path::new("."))).and_then(|f|f.sync_all());}
    Ok(())
}
fn journal(root:&Path)->Result<Journal,String>{
    let path=root.join(JOURNAL);
    if !path.exists() && backup(&path).is_file(){fs::rename(backup(&path),&path).map_err(error)?;}
    if !path.exists(){return Ok(Journal{version:1,..Default::default()});}
    if path.is_symlink(){return Err("Used-media journal cannot be a symbolic link".into());}
    let j:Journal=serde_json::from_slice(&fs::read(&path).map_err(error)?).map_err(|e|format!("Used-media journal needs recovery: {e}"))?;
    if j.version!=1{return Err("Unsupported used-media journal version".into());}
    for leftover in [backup(&path),pending_file(&path)] {
        if leftover.exists() {
            if leftover.is_symlink(){return Err("Unsafe used-media recovery state".into());}
            let old:Journal=serde_json::from_slice(&fs::read(&leftover).map_err(error)?).map_err(|_|"Changed journal recovery file preserved".to_owned())?;
            if old.version!=1{return Err("Unknown journal recovery state preserved".into());}
            fs::remove_file(leftover).map_err(error)?;
        }
    }
    Ok(j)
}
fn save(root:&Path,j:&Journal)->Result<(),String>{replace(&root.join(JOURNAL),&serde_json::to_vec_pretty(j).map_err(error)?)}
fn secure_parent(root:&Path,parent:&Path)->Result<(),String>{
    let relative=parent.strip_prefix(root).map_err(error)?;let mut at=root.to_path_buf();
    for part in relative.components(){if !matches!(part,Component::Normal(_)){return Err("Unsafe used-media destination".into());}at.push(part.as_os_str());
        match fs::symlink_metadata(&at){Ok(m) if m.is_dir()&&!m.file_type().is_symlink()=>{},Ok(_)=>return Err(format!("Unsafe used-media directory: {}",at.display())),Err(e) if e.kind()==std::io::ErrorKind::NotFound=>fs::create_dir(&at).map_err(error)?,Err(e)=>return Err(error(e))}
    }Ok(())
}
fn archive_folder_for_source(root:&Path,source:&Path)->Result<(PathBuf,PathBuf),String>{
    let rel=source.strip_prefix(root).map_err(|_|"Used source is outside its imported library".to_owned())?;
    let mut components=rel.components();
    if let Some(Component::Normal(first))=components.next(){
        let name=first.to_string_lossy();
        if name.eq_ignore_ascii_case("Clips")||name.eq_ignore_ascii_case("Supporting clips"){
            let folder=root.join(first);
            let metadata=fs::symlink_metadata(&folder).map_err(error)?;
            if metadata.file_type().is_symlink()||!metadata.is_dir(){return Err(format!("Unsafe media library folder: {}",folder.display()));}
            let relative=source.strip_prefix(&folder).map_err(error)?.to_path_buf();
            if relative.as_os_str().is_empty(){return Err("Used source must be a file inside its media library".into());}
            return Ok((folder,relative));
        }
    }
    Ok((root.to_path_buf(),rel.to_path_buf()))
}
fn destination(root:&Path,_project:&Path,source:&Path,reserved:&mut HashSet<PathBuf>)->Result<PathBuf,String>{
    let (archive_root,rel)=archive_folder_for_source(root,source)?;
    if rel.components().any(|p|!matches!(p,Component::Normal(_)))
        || rel.components().any(|p|p.as_os_str().to_string_lossy().eq_ignore_ascii_case("used")){
        return Err("Source is already in a used area".into());
    }
    let base=archive_root.join("used").join(rel);
    let stem=base.file_stem().unwrap_or_default().to_string_lossy();
    let ext=base.extension().map(|s|format!(".{}",s.to_string_lossy())).unwrap_or_default();
    for n in 1u32..100000 {
        let candidate=if n==1{base.clone()}else{base.with_file_name(format!("{stem} ({n}){ext}"))};
        if !candidate.exists()&&!candidate.is_symlink()&&reserved.insert(candidate.clone()){return Ok(candidate);}
    }
    Err("Too many filename collisions in used media".into())
}
fn rewrite(value:&mut serde_json::Value,map:&BTreeMap<String,String>){match value{serde_json::Value::String(s)=>{if let Some(next)=map.get(s){*s=next.clone();}},serde_json::Value::Array(v)=>for item in v {rewrite(item,map)},serde_json::Value::Object(v)=>for item in v.values_mut(){rewrite(item,map)},_=>{}}}
fn verify_document(bytes:&[u8])->Result<concat_project::Project,String>{
    let value=serde_json::from_slice(bytes).map_err(error)?;
    let project=concat_project::doc::from_document(&value).ok_or("Generated native project failed reopening")?;
    for item in &project.media {if !item.placeholder {File::open(&item.path).map_err(|e|format!("Project source cannot be read: {}: {e}",item.path))?;}}
    Ok(project)
}
fn validate_entry_paths(root:&Path,e:&Entry)->Result<(),String>{
    if !e.original.starts_with(root)
        || e.original.components().any(|c|matches!(c,Component::ParentDir))
        || e.relocated.components().any(|c|matches!(c,Component::ParentDir))
        || e.original.strip_prefix(root).map_err(error)?.components()
            .any(|c|c.as_os_str().to_string_lossy().eq_ignore_ascii_case("used")) {
        return Err("Unsafe used-media recovery path; files preserved".into());
    }
    let (archive_root,_)=archive_folder_for_source(root,&e.original)?;
    let legacy=root.join("used");
    let nested=archive_root.join("used");
    if !e.relocated.starts_with(&legacy)&&!e.relocated.starts_with(&nested){
        return Err("Unsafe used-media destination; files preserved".into());
    }
    let parent=e.original.parent().ok_or("No original parent")?;
    if parent.canonicalize().map_err(error)?!=parent {return Err("Unsafe original parent; files preserved".into());}
    if e.original.exists() && e.original.canonicalize().map_err(error)?!=e.original {return Err("Unsafe original path; files preserved".into());}
    secure_parent(root,e.relocated.parent().ok_or("No recovery parent")?)
}
fn move_file(source:&Path,target:&Path)->Result<(),String>{
    if fs::symlink_metadata(target).is_ok(){return Err(format!("Move destination already exists: {}",target.display()));}
    fs::rename(source,target).map_err(error)
}
fn rollback_links(root:&Path,p:&Pending)->Result<usize,String>{
    let cancel=AtomicBool::new(false);let mut removed=0;
    for entry in &p.entries {
        validate_entry_paths(root,entry)?;
        if entry.relocated.exists(){
            if !entry.relocated.is_file() || entry.relocated.is_symlink() || hash(&entry.relocated,&cancel)?!=entry.sha256 {return Err(format!("Changed recovery destination preserved: {}",entry.relocated.display()));}
            if p.moved {
                if entry.original.exists() || entry.original.is_symlink(){return Err("Original path occupied during rollback; both files preserved".into());}
                move_file(&entry.relocated,&entry.original)?;
            } else {
                if hash(&entry.original,&cancel)?!=entry.sha256 {return Err(format!("Original compatibility reference changed: {}",entry.original.display()));}
                fs::remove_file(&entry.relocated).map_err(error)?;
            }
            removed+=1;
        } else if p.moved && (stamp(&entry.original).ok()!=Some((entry.size,entry.modified_ns)) || hash(&entry.original,&cancel)?!=entry.sha256) {return Err("Original media changed or missing during rollback".into());}
    }Ok(removed)
}
fn recover_locked(root:&Path,j:&mut Journal)->Result<RecoveryReport,String>{
    let Some(p)=j.pending.clone() else{return Ok(Default::default());};
    if p.project.canonicalize().map_err(error)?!=p.project {return Err("Generated project location changed during recovery".into());}
    for e in &p.entries {validate_entry_paths(root,e)?;}
    let manifest=p.project.join("concat.json");
    if !manifest.exists() && backup(&manifest).exists(){fs::rename(backup(&manifest),&manifest).map_err(error)?;}
    let bytes=fs::read(&manifest).map_err(|e|format!("Cannot recover generated project {}: {e}",p.project.display()))?;
    let current=hash_bytes(&bytes);let mut report=RecoveryReport::default();
    if current==p.after_sha {
        verify_document(&bytes)?;let no_cancel=AtomicBool::new(false);
        for e in &p.entries {if hash(&e.relocated,&no_cancel)?!=e.sha256 || if p.moved {e.original.exists() || e.original.is_symlink()} else {hash(&e.original,&no_cancel)?!=e.sha256} {return Err("Used-media recovery hash mismatch; all files preserved".into());}}
        for e in p.entries {j.committed.insert(e.original.clone(),e);report.committed+=1;}
    } else if current==p.before_sha {report.rolled_back=rollback_links(root,&p)?;}
    else {return Err(format!("Generated project changed during recovery; no files overwritten: {}",p.project.display()));}
    // Temporary files are owned by this recorded operation; retain changed files for manual recovery.
    let temp=pending_file(&manifest);if temp.exists(){if hash_bytes(&fs::read(&temp).map_err(error)?)==p.after_sha {fs::remove_file(temp).map_err(error)?;}else{return Err("Changed pending project retained for recovery".into());}}
    let saved=backup(&manifest);if saved.exists(){if hash_bytes(&fs::read(&saved).map_err(error)?)==p.before_sha {fs::remove_file(saved).map_err(error)?;}else{return Err("Changed project backup retained for recovery".into());}}
    j.pending=None;save(root,j)?;Ok(report)
}
pub fn recover(library:&Path)->Result<RecoveryReport,String>{let root=library.canonicalize().map_err(error)?;let _lease=lock(&root)?;let mut j=journal(&root)?;recover_locked(&root,&mut j)}
/// Compatibility paths with unchanged source identity are hidden from the available-media inventory.
pub fn excluded_paths(library:&Path)->Result<HashSet<PathBuf>,String>{
    let root=library.canonicalize().map_err(error)?;let path=root.join(JOURNAL);
    if !path.exists() && !backup(&path).exists(){return Ok(HashSet::new());}
    // Normal inventory reads are read-only, including libraries on read-only volumes.
    let mut j=if path.is_file() && !path.is_symlink() && !backup(&path).exists() && !pending_file(&path).exists() {
        serde_json::from_slice::<Journal>(&fs::read(&path).map_err(error)?).map_err(error)?
    } else {let _lease=lock(&root)?;let mut j=journal(&root)?;recover_locked(&root,&mut j)?;j};
    if j.version!=1{return Err("Unsupported used-media inventory version".into());}
    if j.pending.is_some(){let _lease=lock(&root)?;j=journal(&root)?;recover_locked(&root,&mut j)?;}
    Ok(j.committed.iter().filter(|(path,e)|stamp(path).is_ok_and(|s|s==(e.size,e.modified_ns))).map(|(p,_)|p.clone()).collect())
}
#[cfg(windows)]
fn same_path(a:&Path,b:&Path)->bool{
    let normalize=|path:&Path|{
        let value=path.to_string_lossy().replace('/',"\\");
        let value=if let Some(rest)=value.strip_prefix("\\\\?\\UNC\\"){
            format!("\\\\{rest}")
        }else if let Some(rest)=value.strip_prefix("\\\\?\\"){
            rest.to_owned()
        }else{
            value
        };
        value.trim_end_matches('\\').to_lowercase()
    };
    normalize(a)==normalize(b)
}
#[cfg(not(windows))]
fn same_path(a:&Path,b:&Path)->bool{a==b}

/// A project package archives supporting media at the shared Supporting clips/used level.
/// For per-story shared folders, keep the story directory below that archive root.
pub fn supporting_archive_root(folder:&Path)->PathBuf{
    folder.parent().filter(|parent|parent.file_name().is_some_and(|name|name.to_string_lossy().eq_ignore_ascii_case("Supporting clips")))
        .unwrap_or(folder).to_path_buf()
}

fn read_journal_for_inventory(root:&Path)->Result<Journal,String>{
    let path=root.join(JOURNAL);
    if !path.exists()&&!backup(&path).exists()&&!pending_file(&path).exists(){
        return Ok(Journal{version:1,..Default::default()});
    }
    let mut state=if path.is_file()&&!path.is_symlink()&&!backup(&path).exists()&&!pending_file(&path).exists(){
        serde_json::from_slice::<Journal>(&fs::read(&path).map_err(error)?).map_err(error)?
    }else{
        let _lease=lock(root)?;let mut state=journal(root)?;recover_locked(root,&mut state)?;state
    };
    if state.version!=1{return Err("Unsupported used-media inventory version".into());}
    if state.pending.is_some(){
        let _lease=lock(root)?;state=journal(root)?;recover_locked(root,&mut state)?;
    }
    Ok(state)
}

/// Committed source-to-archive mappings for a media library. Missing or changed archive files are errors.
pub fn archived_sources(library:&Path)->Result<Vec<(PathBuf,PathBuf)>,String>{
    let root=library.canonicalize().map_err(error)?;
    let state=read_journal_for_inventory(&root)?;
    let mut archived=Vec::new();
    for (original,entry) in state.committed{
        if fs::symlink_metadata(&original).is_ok(){continue;}
        if !original.starts_with(&root){return Err("Unsafe archived source path in used-media journal".into());}
        let (archive_root,_)=archive_folder_for_source(&root,&original)?;
        if !entry.relocated.starts_with(root.join("used"))&&!entry.relocated.starts_with(archive_root.join("used")){
            return Err("Unsafe archived destination in used-media journal".into());
        }
        let metadata=fs::symlink_metadata(&entry.relocated).map_err(|e|format!("Archived media is missing: {}: {e}",entry.relocated.display()))?;
        if !metadata.is_file()||metadata.file_type().is_symlink(){return Err(format!("Archived media is not a regular file: {}",entry.relocated.display()));}
        if hash(&entry.relocated,&AtomicBool::new(false))?!=entry.sha256{
            return Err(format!("Archived media changed after relocation: {}",entry.relocated.display()));
        }
        archived.push((original,entry.relocated));
    }
    Ok(archived)
}

pub fn archived_source_matches(archived:&[(PathBuf,PathBuf)],source:&Path)->bool{
    archived.iter().any(|(original,_)|same_path(original,source))
}

pub fn archived_path(library:&Path,source:&Path)->Result<Option<PathBuf>,String>{
    if fs::symlink_metadata(source).is_ok(){return Ok(None);}
    let archived=archived_sources(library)?;
    Ok(archived.into_iter().find(|(original,_)|same_path(original,source)).map(|(_,relocated)|relocated))
}

pub fn relocate_used(library:&Path,project:&Path,consumed:&[PathBuf])->Result<RelocationReport,String>{relocate_with_cancel(library,project,consumed,&AtomicBool::new(false))}
pub fn relocate_with_cancel(library:&Path,project:&Path,consumed:&[PathBuf],cancel:&AtomicBool)->Result<RelocationReport,String>{relocate_inner(library,project,consumed,cancel,None)}
fn relocate_inner(library:&Path,project:&Path,consumed:&[PathBuf],cancel:&AtomicBool,fail_after:Option<usize>)->Result<RelocationReport,String>{
    let root=library.canonicalize().map_err(error)?;let project=project.canonicalize().map_err(error)?;
    let _lease=lock(&root)?;let mut j=journal(&root)?;recover_locked(&root,&mut j)?;check_cancel(cancel)?;
    let manifest=project.join("concat.json");if manifest.is_symlink(){return Err("Generated manifest cannot be a symlink".into());}
    let before=fs::read(&manifest).map_err(error)?;let native=verify_document(&before)?;
    let ids:HashSet<_>=native.timelines.iter().flat_map(|t|&t.clips).filter(|c|c.kind.is_visual()).map(|c|c.media_id.as_str()).collect();
    let actual:HashSet<PathBuf>=native.media.iter().filter(|m|ids.contains(m.id.as_str()) && matches!(m.kind,concat_project::model::MediaKind::Image|concat_project::model::MediaKind::Video)).map(|m|PathBuf::from(&m.path)).collect();
    let mut unique=std::collections::BTreeSet::new();for path in consumed {
        let absolute=if path.exists(){path.canonicalize().map_err(error)?}else{path.clone()};
        unique.insert(absolute);
    }
    if unique.is_empty(){return Err("No actually consumed picture media to archive".into());}
    let mut entries=Vec::new();let mut reserved=HashSet::new();let mut already_archived=0;
    for source in unique {
        check_cancel(cancel)?;
        if let Some(old)=j.committed.get(&source) {
            if old.project==project && actual.contains(&old.relocated) {
                if (source.exists() && hash(&source,cancel)?!=old.sha256) || hash(&old.relocated,cancel)?!=old.sha256 {return Err("Previously archived project media changed; files preserved".into());}
                already_archived+=1;continue;
            }
            if source.exists() && hash(&source,cancel)?==old.sha256 {return Err(format!("Source was already consumed; refresh the library: {}",source.display()));}
        }
        if !actual.contains(&source){return Err(format!("Refusing to archive unused media or narration: {}",source.display()));}
        let (size,modified_ns)=stamp(&source)?;let sha256=hash(&source,cancel)?;
        if stamp(&source)?!=(size,modified_ns){return Err("Media changed during archival preflight; refresh library".into());}
        let relocated=destination(&root,&project,&source,&mut reserved)?;
        secure_parent(&root,relocated.parent().ok_or("No destination parent")?)?;
        entries.push(Entry{original:source,relocated,size,modified_ns,sha256,project:project.clone()});
    }
    if entries.is_empty(){return Ok(RelocationReport{entries,compatibility_links:0,already_archived});}
    let map:BTreeMap<_,_>=entries.iter().map(|e|(e.original.to_string_lossy().into_owned(),e.relocated.to_string_lossy().into_owned())).collect();
    let mut document:serde_json::Value=serde_json::from_slice(&before).map_err(error)?;rewrite(&mut document,&map);
    let after=serde_json::to_vec_pretty(&document).map_err(error)?;
    let pending=Pending{project:project.clone(),before_sha:hash_bytes(&before),after_sha:hash_bytes(&after),entries:entries.clone(),moved:true};
    j.pending=Some(pending.clone());save(&root,&j)?;
    let outcome=(||->Result<(),String>{
        for (index,e) in entries.iter().enumerate(){check_cancel(cancel)?;
            if fail_after==Some(index){return Err("Injected archival failure".into());}
            secure_parent(&root,e.relocated.parent().ok_or("No destination parent")?)?;
            if stamp(&e.original)?!=(e.size,e.modified_ns) || hash(&e.original,cancel)?!=e.sha256 {return Err("Media changed before move".into());}
            move_file(&e.original,&e.relocated)?;
            if stamp(&e.relocated)?!=(e.size,e.modified_ns) || hash(&e.relocated,cancel)?!=e.sha256 {return Err("Media changed during archival; transaction rolled back".into());}
        }
        check_cancel(cancel)?;if hash_bytes(&fs::read(&manifest).map_err(error)?)!=pending.before_sha{return Err("Generated project was edited during archival".into());}
        let reopened=verify_document(&after)?;
        if reopened.active().clips.len()!=native.active().clips.len(){return Err("Archival changed the editable clip inventory".into());}
        replace(&manifest,&after)?;verify_document(&fs::read(&manifest).map_err(error)?)?;Ok(())
    })();
    if let Err(reason)=outcome {
        let now=fs::read(&manifest).map_err(error)?;
        if hash_bytes(&now)==pending.after_sha {replace(&manifest,&before)?;}
        match recover_locked(&root,&mut j){Ok(_)=>return Err(format!("{reason}. Original media and valid project retained at {}",project.display())),Err(recovery)=>return Err(format!("{reason}. Recovery required: {recovery}"))}
    }
    for e in &entries {j.committed.insert(e.original.clone(),e.clone());}j.pending=None;
    // If this final journal write is interrupted, recovery recognizes the committed manifest hash.
    save(&root,&j).map_err(|e|format!("Project sources are safe at {}; journal recovery required: {e}",project.display()))?;
    Ok(RelocationReport{compatibility_links:0,entries,already_archived})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_extended_and_unc_paths_match_archived_sources(){
        assert!(same_path(Path::new(r"C:\Media\shot.mp4"),Path::new(r"\\?\C:\Media\shot.mp4")));
        assert!(same_path(Path::new(r"\\server\share\shot.mp4"),Path::new(r"\\?\UNC\server\share\shot.mp4")));
    }
    use concat_project::doc::{to_document,DocumentSettings};
    use concat_project::model::{Clip,ClipKind,MediaItem,MediaKind,Project};
    use std::sync::Arc;
    struct Fixture {root:PathBuf,project:PathBuf,paths:Vec<PathBuf>,audio:PathBuf}
    impl Drop for Fixture {fn drop(&mut self){let _=fs::remove_dir_all(&self.root);}}
    fn fixture(count:usize)->Fixture {
        let root=std::env::temp_dir().join(format!("concat-used-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(root.join("Match/Éala")).unwrap();let root=root.canonicalize().unwrap();
        let project=root.join("generated");fs::create_dir(&project).unwrap();
        let audio=root.join("narration.wav");fs::write(&audio,b"unchanged narration").unwrap();
        let mut native=Project::new();let mut paths=Vec::new();
        for index in 0..count {
            let path=root.join(format!("Match/Éala/shot {index}.{}",if index%3==0{"mp4"}else{"jpg"}));fs::write(&path,format!("unique source bytes {index}")).unwrap();
            let id=format!("m{index}");let video=index%3==0;
            native.media.push(MediaItem{id:id.clone(),path:path.to_string_lossy().into_owned(),kind:if video{MediaKind::Video}else{MediaKind::Image},width:Some(1920),height:Some(1080),duration:Some(20.0),..Default::default()});
            let mut clip=Clip::blank(format!("c{index}"),"T1",if video{ClipKind::Video}else{ClipKind::Image},"shot",index as f64,1.0);clip.media_id=id;native.active_mut().clips.push(Arc::new(clip));paths.push(path);
        }
        native.media.push(MediaItem{id:"voice".into(),path:audio.to_string_lossy().into_owned(),kind:MediaKind::Audio,duration:Some(20.0),..Default::default()});
        let mut voice=Clip::blank("voice","T3",ClipKind::Audio,"narration",0.0,20.0);voice.media_id="voice".into();native.active_mut().clips.push(Arc::new(voice));
        let settings=DocumentSettings{name:"Story".into(),width:1920,height:1080,rate_num:30,rate_den:1};
        fs::write(project.join("concat.json"),serde_json::to_vec_pretty(&to_document(&settings,&native)).unwrap()).unwrap();
        Fixture{root,project,paths,audio}
    }
    #[test]
    fn thirteen_unique_consumed_files_move_and_generated_project_reopens(){
        let f=fixture(13);let old=fs::read(f.project.join("concat.json")).unwrap();
        let unused=f.root.join("unused.jpg");fs::write(&unused,b"unused").unwrap();
        let mut consumed=f.paths.clone();consumed.extend(f.paths.clone());
        let report=relocate_used(&f.root,&f.project,&consumed).unwrap();assert_eq!(report.entries.len(),13);assert_eq!(report.compatibility_links,0);
        let new=verify_document(&fs::read(f.project.join("concat.json")).unwrap()).unwrap();
        let old=concat_project::doc::from_document(&serde_json::from_slice(&old).unwrap()).unwrap();assert_eq!(new.active().clips,old.active().clips);
        for e in &report.entries {assert!(e.relocated.starts_with(f.root.join("used/Match/Éala")));assert!(!e.original.exists());assert!(e.relocated.is_file());}
        assert!(new.media.iter().filter(|m|m.kind!=MediaKind::Audio).all(|m|Path::new(&m.path).starts_with(f.root.join("used"))));
        assert_eq!(new.media.iter().find(|m|m.kind==MediaKind::Audio).unwrap().path,f.audio.to_string_lossy());
        let excluded=excluded_paths(&f.root).unwrap();assert_eq!(excluded.len(),0);assert!(!excluded.contains(&unused));assert!(!excluded.contains(&f.audio));
        let repeated=relocate_used(&f.root,&f.project,&f.paths).unwrap();assert!(repeated.entries.is_empty());
    }
    #[test]
    fn separate_library_archive_retries_after_intro_lock_without_reconsuming_body(){
        let f=fixture(2);
        let normal=f.root.join("normal");let intro=f.root.join("intro");
        fs::create_dir(&normal).unwrap();fs::create_dir(&intro).unwrap();
        let ip=intro.join("shot.mp4");let np=normal.join("shot.jpg");
        fs::rename(&f.paths[0],&ip).unwrap();fs::rename(&f.paths[1],&np).unwrap();
        let manifest=f.project.join("concat.json");
        let mut doc:serde_json::Value=serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        let map=BTreeMap::from([(f.paths[0].to_string_lossy().into_owned(),ip.to_string_lossy().into_owned()),(f.paths[1].to_string_lossy().into_owned(),np.to_string_lossy().into_owned())]);
        rewrite(&mut doc,&map);fs::write(&manifest,serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        let cache=f.root.join("normal-cache.json");let icache=f.root.join("intro-cache.json");
        let second=(intro.clone(),vec![ip.clone()],icache);
        let lease=lock(&intro).unwrap();let cancel=AtomicBool::new(false);
        let first=finish_libraries(&normal,&f.project,&[np.clone()],&cache,Some(&second),&cancel);
        assert!(first.result.is_err());assert!(!np.exists());assert!(ip.exists());
        assert!(verify_document(&fs::read(&manifest).unwrap()).is_ok());
        drop(lease);
        let result=finish_libraries(&normal,&f.project,&[np.clone()],&cache,Some(&second),&cancel).result.unwrap();
        assert_eq!(result.already_archived,1);assert_eq!(result.entries.len(),1);assert!(!ip.exists());
        let p=verify_document(&fs::read(&manifest).unwrap()).unwrap();
        assert!(p.media.iter().any(|m|Path::new(&m.path).starts_with(normal.join("used"))));
        assert!(p.media.iter().any(|m|Path::new(&m.path).starts_with(intro.join("used"))));
        assert!(f.audio.exists());
    }
    #[test]
    fn supporting_media_moves_into_its_own_used_folder_while_intro_stays_untouched() {
        let f=fixture(3);
        let normal=f.root.join("Clips");let supporting=f.root.join("Supporting clips");let intro=f.root.join("intro");
        fs::create_dir(&normal).unwrap();fs::create_dir(&supporting).unwrap();fs::create_dir(&intro).unwrap();
        let np=normal.join("shot.jpg");let sp=supporting.join("support.jpg");let ip=intro.join("intro.mp4");
        fs::rename(&f.paths[0],&np).unwrap();fs::rename(&f.paths[1],&sp).unwrap();fs::rename(&f.paths[2],&ip).unwrap();
        let manifest=f.project.join("concat.json");
        let mut doc:serde_json::Value=serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        let map=BTreeMap::from([
            (f.paths[0].to_string_lossy().into_owned(),np.to_string_lossy().into_owned()),
            (f.paths[1].to_string_lossy().into_owned(),sp.to_string_lossy().into_owned()),
            (f.paths[2].to_string_lossy().into_owned(),ip.to_string_lossy().into_owned()),
        ]);
        rewrite(&mut doc,&map);fs::write(&manifest,serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        let normal_cache=f.root.join("normal-cache.json");
        let supporting_job=(supporting.clone(),vec![sp.clone()]);
        let result=finish_all_libraries_with_supporting(&f.root,&f.project,&[np.clone()],&normal_cache,
            Some(&supporting_job),None,&AtomicBool::new(false)).result.unwrap();
        assert_eq!(result.entries.len(),2);
        assert!(!np.exists());assert!(!sp.exists());assert!(ip.is_file());
        assert!(!f.root.join("used").exists());
        let reopened=verify_document(&fs::read(&manifest).unwrap()).unwrap();
        assert!(reopened.media.iter().any(|m|Path::new(&m.path).starts_with(normal.join("used"))));
        assert!(reopened.media.iter().any(|m|Path::new(&m.path).starts_with(supporting.join("used"))));
        assert_eq!(reopened.media.iter().find(|m|m.id=="m2").unwrap().path,ip.to_string_lossy());
        assert_eq!(archived_path(&supporting,&sp).unwrap(),Some(supporting.join("used/support.jpg")));
        assert!(f.audio.exists());
    }
    #[test]
    fn clips_subfolder_archives_under_clips_not_at_project_root() {
        let f=fixture(1);
        let clips=f.root.join("Clips");let source=clips.join("Match/Éala/shot 0.mp4");
        fs::create_dir_all(source.parent().unwrap()).unwrap();fs::rename(&f.paths[0],&source).unwrap();
        let manifest=f.project.join("concat.json");
        let mut doc:serde_json::Value=serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        rewrite(&mut doc,&BTreeMap::from([(f.paths[0].to_string_lossy().into_owned(),source.to_string_lossy().into_owned())]));
        fs::write(&manifest,serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        let report=relocate_used(&f.root,&f.project,&[source.clone()]).unwrap();
        assert_eq!(report.entries[0].relocated,clips.join("used/Match/Éala/shot 0.mp4"));
        assert!(!f.root.join("used").exists());
    }
    #[test]
    fn supporting_archive_root_keeps_per_story_folders_under_shared_used() {
        let root=Path::new("/library/Supporting clips");
        assert_eq!(supporting_archive_root(&root.join("Story")),root);
        assert_eq!(supporting_archive_root(root),root);
    }
    #[test]
    fn retry_after_supporting_archive_failure_does_not_reconsume_main_media() {
        let f=fixture(2);
        let normal=f.root.join("Clips");let supporting=f.root.join("Supporting clips");
        fs::create_dir(&normal).unwrap();fs::create_dir(&supporting).unwrap();
        let np=normal.join("shot.jpg");let sp=supporting.join("support.mp4");
        fs::rename(&f.paths[0],&np).unwrap();fs::rename(&f.paths[1],&sp).unwrap();
        let manifest=f.project.join("concat.json");
        let mut doc:serde_json::Value=serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        rewrite(&mut doc,&BTreeMap::from([
            (f.paths[0].to_string_lossy().into_owned(),np.to_string_lossy().into_owned()),
            (f.paths[1].to_string_lossy().into_owned(),sp.to_string_lossy().into_owned()),
        ]));
        fs::write(&manifest,serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
        let support_job=(supporting.clone(),vec![sp.clone()]);
        let lease=lock(&supporting).unwrap();
        let first=finish_all_libraries_with_supporting(&normal,&f.project,&[np.clone()],&f.root.join("cache.json"),
            Some(&support_job),None,&AtomicBool::new(false));
        assert!(first.result.is_err());assert!(!np.exists());assert!(sp.is_file());
        assert!(verify_document(&fs::read(&manifest).unwrap()).is_ok());
        drop(lease);
        let second=finish_all_libraries_with_supporting(&normal,&f.project,&[np.clone()],&f.root.join("cache.json"),
            Some(&support_job),None,&AtomicBool::new(false)).result.unwrap();
        assert_eq!(second.already_archived,1);assert_eq!(second.entries.len(),1);
        assert!(!sp.exists());assert!(supporting.join("used/support.mp4").is_file());
        let reopened=verify_document(&fs::read(&manifest).unwrap()).unwrap();
        assert!(reopened.media.iter().any(|m|Path::new(&m.path)==supporting.join("used/support.mp4")));
    }
    #[test]
    fn failed_link_sequence_rolls_back_and_preserves_project_and_originals(){
        let f=fixture(3);let before=fs::read(f.project.join("concat.json")).unwrap();
        let result=relocate_inner(&f.root,&f.project,&f.paths,&AtomicBool::new(false),Some(1));assert!(result.is_err());
        assert_eq!(fs::read(f.project.join("concat.json")).unwrap(),before);
        for p in &f.paths {assert!(p.is_file());}
        let j=journal(&f.root).unwrap();assert!(j.pending.is_none());assert!(j.committed.is_empty());
        assert_eq!(excluded_paths(&f.root).unwrap().len(),0);
    }
    #[test]
    fn collisions_never_overwrite_and_cancel_never_archives(){
        let f=fixture(1);let dest=f.root.join("used/Match/Éala/shot 0.mp4");fs::create_dir_all(dest.parent().unwrap()).unwrap();fs::write(&dest,b"existing user file").unwrap();
        assert!(relocate_with_cancel(&f.root,&f.project,&f.paths,&AtomicBool::new(true)).is_err());assert!(excluded_paths(&f.root).unwrap().is_empty());
        let report=relocate_used(&f.root,&f.project,&f.paths).unwrap();assert!(report.entries[0].relocated.to_string_lossy().contains("(2)"));assert_eq!(fs::read(&dest).unwrap(),b"existing user file");
    }
    #[test]
    fn narration_and_unconsumed_sources_are_never_retired(){
        let f=fixture(1);let unreferenced=f.root.join("other.jpg");fs::write(&unreferenced,b"other").unwrap();
        for path in [&f.audio,&unreferenced] {assert!(relocate_used(&f.root,&f.project,&[path.clone()]).is_err());assert!(path.is_file());}
        assert!(excluded_paths(&f.root).unwrap().is_empty());
    }
    #[test]
    fn interrupted_committed_manifest_recovers_forward_without_duplicate_files(){
        let f=fixture(1);let manifest=f.project.join("concat.json");let before=fs::read(&manifest).unwrap();
        let destination=f.root.join("used/Match/Éala/shot 0.mp4");secure_parent(&f.root,destination.parent().unwrap()).unwrap();move_file(&f.paths[0],&destination).unwrap();
        let (size,modified_ns)=stamp(&destination).unwrap();let entry=Entry{original:f.paths[0].clone(),relocated:destination.clone(),size,modified_ns,sha256:hash(&destination,&AtomicBool::new(false)).unwrap(),project:f.project.clone()};
        let mut value:serde_json::Value=serde_json::from_slice(&before).unwrap();rewrite(&mut value,&BTreeMap::from([(entry.original.to_string_lossy().into_owned(),entry.relocated.to_string_lossy().into_owned())]));let after=serde_json::to_vec_pretty(&value).unwrap();
        let j=Journal{version:1,pending:Some(Pending{project:f.project.clone(),before_sha:hash_bytes(&before),after_sha:hash_bytes(&after),entries:vec![entry],moved:true}),..Default::default()};save(&f.root,&j).unwrap();replace(&manifest,&after).unwrap();
        assert_eq!(recover(&f.root).unwrap().committed,1);assert_eq!(excluded_paths(&f.root).unwrap().len(),0);assert!(destination.is_file());assert!(!f.paths[0].exists());
    }
    #[test]
    fn interrupted_precommit_links_recover_back_and_readers_keep_valid_paths(){
        let f=fixture(1);let before=fs::read(f.project.join("concat.json")).unwrap();let target=f.root.join("used/recover.mp4");secure_parent(&f.root,target.parent().unwrap()).unwrap();move_file(&f.paths[0],&target).unwrap();let(size,modified_ns)=stamp(&target).unwrap();
        let e=Entry{original:f.paths[0].clone(),relocated:target.clone(),size,modified_ns,sha256:hash(&target,&AtomicBool::new(false)).unwrap(),project:f.project.clone()};
        save(&f.root,&Journal{version:1,pending:Some(Pending{project:f.project.clone(),before_sha:hash_bytes(&before),after_sha:"not committed".into(),entries:vec![e],moved:true}),..Default::default()}).unwrap();
        assert_eq!(recover(&f.root).unwrap().rolled_back,1);assert!(!target.exists());assert!(f.paths[0].exists());verify_document(&before).unwrap();
    }
    #[test]
    fn completed_archive_reports_remaining_inventory_refresh_failures(){
        let f=fixture(1);
        // This new remaining candidate has no cache and the source-check probe is unavailable.
        // An archive can commit successfully while this independent inventory refresh fails.
        let remaining=f.root.join("unreadable.jpg");fs::write(&remaining,b"not a decodable picture").unwrap();
        let cache=f.root.join("catalog.json");
        let finish=finish(&f.root,&f.project,&f.paths,&cache,&AtomicBool::new(false));
        assert_eq!(finish.result.unwrap().entries.len(),1);
        let refreshed=finish.refresh.unwrap();assert_eq!(refreshed.failures.len(),1);
        assert!(finish.cache_warning.unwrap().contains("1 remaining media could not be refreshed"));
        assert!(remaining.is_file());
        assert_eq!(excluded_paths(&f.root).unwrap().len(),0);
        verify_document(&fs::read(f.project.join("concat.json")).unwrap()).unwrap();
    }
    #[test]
    fn library_lock_prevents_two_windows_consuming_the_same_sources(){
        let f=fixture(1);let _lease=lock(&f.root).unwrap();assert!(relocate_used(&f.root,&f.project,&f.paths).unwrap_err().contains("Another C Builder"));
    }
    #[cfg(unix)]
    #[test]
    fn used_directory_symlink_is_refused_without_touching_its_target(){
        let f=fixture(1);let other=f.root.join("outside");fs::create_dir(&other).unwrap();std::os::unix::fs::symlink(&other,f.root.join("used")).unwrap();
        assert!(relocate_used(&f.root,&f.project,&f.paths).is_err());assert_eq!(fs::read_dir(&other).unwrap().count(),0);assert!(f.paths[0].is_file());
    }
}

#[derive(Debug)]
pub struct Finish {
    pub result:Result<RelocationReport,String>,
    pub refresh:Option<crate::c_builder::ScanReport>,
    pub cache_warning:Option<String>,
    pub intro_refresh:Option<crate::c_builder::ScanReport>,
}
/// Complete relocation, cache updates and visible inventory before the UI reports completion.
pub fn finish(library:&Path,project:&Path,consumed:&[PathBuf],cache:&Path,cancel:&AtomicBool)->Finish {
    finish_kind(library,project,consumed,cache,cancel,false)
}
fn finish_kind(library:&Path,project:&Path,consumed:&[PathBuf],cache:&Path,cancel:&AtomicBool,intro:bool)->Finish {
    let result=relocate_with_cancel(library,project,consumed,cancel);
    let mut refresh=None;let mut warnings=Vec::new();
    if let Ok(report)=&result{
        let names:Vec<_>=report.entries.iter().map(|e|e.original.to_string_lossy().into_owned()).collect();
        if let Err(e)=crate::c_builder::mark_used(cache,&names){warnings.push(e);}
        let scan=if intro{
            let project_name=consumed.first().and_then(|source|source.parent())
                .and_then(|folder|folder.file_name()).map(|name|name.to_string_lossy()).unwrap_or_default();
            crate::c_builder::scan_project_intro(library,&project_name,cache,|_,_|{})
        }else{
            crate::c_builder::scan(library,cache,|_,_|{}).map(Some)
        };
        match scan {
            Ok(Some(report))=>{
                if !report.failures.is_empty(){warnings.push(format!("{} remaining media could not be refreshed: {}",report.failures.len(),report.failures.join("; ")));}
                refresh=Some(report);
            },
            Ok(None)=>{},
            Err(e)=>warnings.push(e),
        }
    }
    Finish {result,refresh,cache_warning:(!warnings.is_empty()).then(||warnings.join("; ")),intro_refresh:None}
}

pub fn finish_libraries(library:&Path,project:&Path,consumed:&[PathBuf],cache:&Path,
    intro:Option<&(PathBuf,Vec<PathBuf>,PathBuf)>,cancel:&AtomicBool)->Finish {
    finish_all_libraries(library,project,consumed,cache,intro,cancel)
}

/// Complete archival and inventory refresh for the main, supporting and optional legacy intro libraries.
pub fn finish_all_libraries(library:&Path,project:&Path,consumed:&[PathBuf],cache:&Path,
    intro:Option<&(PathBuf,Vec<PathBuf>,PathBuf)>,cancel:&AtomicBool)->Finish {
    finish_all_libraries_with_supporting(library,project,consumed,cache,None,intro,cancel)
}

/// Archive supporting media in its own library after the main transaction succeeds.
pub fn finish_all_libraries_with_supporting(library:&Path,project:&Path,consumed:&[PathBuf],cache:&Path,
    supporting:Option<&(PathBuf,Vec<PathBuf>)>,
    intro:Option<&(PathBuf,Vec<PathBuf>,PathBuf)>,cancel:&AtomicBool)->Finish {
    let mut normal=if consumed.is_empty(){
        Finish{result:Ok(RelocationReport::default()),refresh:None,cache_warning:None,intro_refresh:None}
    }else{finish(library,project,consumed,cache,cancel)};
    if normal.result.is_err(){return normal;}
    if let Some((root,sources))=supporting.filter(|(_,sources)|!sources.is_empty()){
        let other=Finish{result:relocate_with_cancel(root,project,sources,cancel),refresh:None,cache_warning:None,intro_refresh:None};
        merge_library_finish(&mut normal,other,"Supporting");
    }
    if normal.result.is_err(){return normal;}
    if let Some((root,sources,cache))=intro.filter(|(_,sources,_)|!sources.is_empty()){
        let other=finish_kind(root,project,sources,cache,cancel,true);
        merge_library_finish(&mut normal,other,"Intro");
    }
    normal
}

fn merge_library_finish(normal:&mut Finish,other:Finish,label:&str){
    let Finish{result,refresh,cache_warning,..}=other;
    normal.intro_refresh=refresh;
    if let Some(w)=cache_warning{
        normal.cache_warning=Some(normal.cache_warning.take().map_or(w.clone(),|old|format!("{old}; {w}")));
    }
    match result{
        Ok(mut report)=>{
            if let Ok(current)=&mut normal.result{
                current.entries.append(&mut report.entries);
                current.already_archived+=report.already_archived;
                current.compatibility_links+=report.compatibility_links;
            }
        },
        Err(error)=>normal.result=Err(format!("{label} library archival incomplete: {error}")),
    }
}
