//! Compile the actual GUI queue methods and shared MCP schema, with native UI services stubbed.
use quote::{quote,ToTokens};
use std::{fs,path::PathBuf};
fn main(){
    let root=PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../upstream/src/crates");
    let captions=root.join("concat/src/panes/captions.rs");
    println!("cargo:rerun-if-changed={}",captions.display());
    let parsed=syn::parse_file(&fs::read_to_string(&captions).unwrap()).unwrap();
    let mut methods=Vec::new();let mut arms=Vec::new();
    for item in parsed.items {if let syn::Item::Impl(imp)=item {
        if imp.self_ty.to_token_stream().to_string()!="CaptionsPane"{continue;}
        for item in imp.items {if let syn::ImplItem::Fn(method)=item {
            let name=method.sig.ident.to_string();
            if ["restore_section_captions","caption_batch_busy","section_progress","section_retry_available","start_section_captions","save_groq_batch","advance_groq_batch"].contains(&name.as_str()){methods.push(method.clone());}
            if name=="update"{for statement in method.block.stmts {if let syn::Stmt::Expr(syn::Expr::Match(expr),_)=statement{
                arms.extend(expr.arms.into_iter().filter(|arm|arm.pat.to_token_stream().to_string().contains("CaptionsMsg :: Groq")));
            }}}
        }}
    }}
    assert_eq!(methods.len(),7);assert_eq!(arms.len(),4);
    let out=PathBuf::from(std::env::var("OUT_DIR").unwrap());
    fs::write(out.join("gui_queue.rs"),quote!{impl GuiPane {#(#methods)* pub fn update(&mut self,msg:CaptionsMsg,studio:&mut Studio){match msg {#(#arms)*}}}}.to_string()).unwrap();
    let prod_path=root.join("concat-mcp/src/production.rs");println!("cargo:rerun-if-changed={}",prod_path.display());
    let prod=syn::parse_file(&fs::read_to_string(prod_path).unwrap()).unwrap();
    let mut block=None;let mut detector=None;
    for item in prod.items{if let syn::Item::Fn(function)=item{
        if function.sig.ident=="narration_action"{detector=Some(function.clone());}
        if function.sig.ident=="schema"{for statement in function.block.stmts{if let syn::Stmt::Expr(syn::Expr::If(expr),_)=statement{
            if expr.cond.to_token_stream().to_string()=="narration_action (name)"{block=Some(expr);}
        }}}
    }}
    let block=block.expect("shared narration schema");let detector=detector.unwrap();
    fs::write(out.join("narration_schema.rs"),quote!{#detector pub fn section_schema(name:&str)->Value{#block panic!("not a narration action")}}.to_string()).unwrap();
    let schema_path=root.join("concat-mcp/src/schema.rs");println!("cargo:rerun-if-changed={}",schema_path.display());
    let mut schema=syn::parse_file(&fs::read_to_string(schema_path).unwrap()).unwrap();schema.attrs.clear();schema.items.retain(|item|!matches!(item,syn::Item::Mod(m) if m.ident=="tests"));
    fs::write(out.join("schema_check.rs"),schema.to_token_stream().to_string()).unwrap();
}
