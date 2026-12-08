// SPDX-License-Identifier: AGPL-3.0-or-later
//! Independent source outcomes for a multi-selection caption pass.
use std::collections::{BTreeMap,BTreeSet,VecDeque};
#[derive(Default)]
pub(super) struct GroqBatch {
    pub project:String,
    pub sources:Vec<String>,
    pub pending:VecDeque<String>,
    pub current:Option<String>,
    pub completed:BTreeSet<String>,
    pub failed:BTreeMap<String,String>,
}
impl GroqBatch {
    pub fn select(previous:Option<Self>,project:String,sources:Vec<String>)->Self{
        if let Some(mut batch)=previous.filter(|b|b.project==project&&b.sources==sources&&!b.failed.is_empty()){
            batch.pending=batch.failed.keys().cloned().collect();
            batch.failed.clear();batch.current=None;
            batch
        }else{Self{project,pending:sources.clone().into(),sources,..Self::default()}}
    }
    pub fn next(&mut self)->Option<String>{
        let source=self.pending.pop_front();self.current=source.clone();source
    }
    pub fn finish(&mut self,source:String,result:Result<(),String>){
        if self.current.as_deref()!=Some(source.as_str()){return;}
        self.current=None;
        match result {
            Ok(())=>{self.failed.remove(&source);self.completed.insert(source);},
            Err(error)=>{self.completed.remove(&source);self.failed.insert(source,error);},
        }
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn continues_after_failure_and_retries_only_failures(){
        let sources=vec!["one".into(),"two".into(),"three".into()];
        let mut batch=GroqBatch::select(None,"project".into(),sources.clone());
        assert_eq!(batch.next().as_deref(),Some("one"));batch.finish("one".into(),Ok(()));
        assert_eq!(batch.next().as_deref(),Some("two"));batch.finish("two".into(),Err("bad timing".into()));
        assert_eq!(batch.next().as_deref(),Some("three"));batch.finish("three".into(),Ok(()));
        assert!(batch.next().is_none());assert_eq!(batch.completed.len(),2);assert_eq!(batch.failed.len(),1);
        let mut retry=GroqBatch::select(Some(batch),"project".into(),sources);
        assert_eq!(retry.pending.len(),1);assert_eq!(retry.next().as_deref(),Some("two"));
        retry.finish("two".into(),Ok(()));assert!(retry.next().is_none());
        assert_eq!(retry.completed.len(),3);assert!(retry.failed.is_empty());
    }
    #[test]
    fn changed_project_resets_results_and_unrelated_source_cannot_complete_batch(){
        let sources=vec!["one".into()];
        let mut batch=GroqBatch::select(None,"before".into(),sources.clone());
        batch.next();batch.finish("unrelated".into(),Ok(()));assert!(batch.completed.is_empty());
        batch.finish("one".into(),Err("error".into()));
        let new=GroqBatch::select(Some(batch),"after".into(),sources);
        assert!(new.failed.is_empty());assert_eq!(new.pending.len(),1);
    }
}
