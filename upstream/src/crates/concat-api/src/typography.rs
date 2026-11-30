// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native documentary title recipes shared by live and saved MCP sessions.
//! All styles are ordinary editable title fields and supported keyframes.
use crate::ApiError;
use serde_json::{Value,json};

const FONTS:&[(&str,&[u16])]=&[
    ("Hanken Grotesk",&[400,500,600,700]),
    ("Inter",&[400,600,700,900]),
    ("Montserrat",&[400,700,800,900]),
    ("Archivo Black",&[400]),("Anton",&[400]),
];
const ANCHORS:&[(&str,f64,f64)]=&[
    ("top-left",-0.26,-0.34),("top-center",0.0,-0.34),("top-right",0.26,-0.34),
    ("middle-left",-0.26,0.0),("center",0.0,0.0),("middle-right",0.26,0.0),
    ("bottom-left",-0.26,0.32),("bottom-center",0.0,0.32),("bottom-right",0.26,0.32),
];
const MOTIONS:&[&str]=&["fade","slide-up","slide-down","slide-left","slide-right","push-in","pull-back","pop"];
fn key(property:&str,at:f64,value:f64)->Value{json!({"property":property,"at":at,"value":value,"ease":[0.25,0.1,0.25,1.0]})}
fn motion(id:&str,x:f64,y:f64)->Vec<Value>{
    let mut keys=vec![key("opacity",0.0,0.0),key("opacity",0.16,1.0),key("opacity",0.84,1.0),key("opacity",1.0,0.0)];
    let (prop,base,delta)=match id {
        "slide-up"=>("offsetY",y,0.045),"slide-down"=>("offsetY",y,-0.045),
        "slide-left"=>("offsetX",x,0.055),"slide-right"=>("offsetX",x,-0.055),
        "push-in"=>("scale",1.0,-0.12),"pull-back"=>("scale",1.0,0.12),
        "pop"=>("scale",1.0,-0.2),_=>return keys,
    };
    keys.extend([key(prop,0.0,base+delta),key(prop,0.18,base),key(prop,0.84,base),key(prop,1.0,base-delta*0.4)]);
    keys
}
struct Look {id:&'static str,font:&'static str,weight:u16,size:f64,color:&'static str,plate:&'static str,stroke:f64}
const LOOKS:&[Look]=&[
    Look{id:"documentary",font:"Montserrat",weight:800,size:0.075,color:"#FFFFFF",plate:"",stroke:0.003},
    Look{id:"gold-headline",font:"Montserrat",weight:900,size:0.09,color:"#F6C648",plate:"",stroke:0.002},
    Look{id:"sports-impact",font:"Anton",weight:400,size:0.09,color:"#FFFFFF",plate:"",stroke:0.004},
    Look{id:"news-tag",font:"Inter",weight:700,size:0.052,color:"#FFFFFF",plate:"#B51D35",stroke:0.0},
    Look{id:"minimal",font:"Hanken Grotesk",weight:500,size:0.052,color:"#FFFFFF",plate:"",stroke:0.0},
    Look{id:"keyword-gold",font:"Inter",weight:900,size:0.067,color:"#151515",plate:"#F6C648",stroke:0.0},
    Look{id:"quiet-reflection",font:"Hanken Grotesk",weight:400,size:0.058,color:"#F5E9D3",plate:"",stroke:0.002},
    Look{id:"score-impact",font:"Archivo Black",weight:400,size:0.08,color:"#FFFFFF",plate:"#18273BE0",stroke:0.0},
];
fn style(look:&Look,anchor:&str)->Value {
    let align=if anchor.ends_with("left"){"left"}else if anchor.ends_with("right"){"right"}else{"center"};
    // Auto-size plates to their text; no frame-wide black strips.
    json!({"fontFamily":look.font,"fontWeight":look.weight,"fontSize":look.size,
        "color":look.color,"background":look.plate,"shadow":look.plate.is_empty(),
        "strokeWidth":look.stroke,"strokeColor":"#101018","opacity":1.0,
        "backgroundRadius":0.007,"backgroundPaddingX":0.014,"backgroundPaddingY":0.008,
        "maxWidth":0.0,"maxHeight":0.0,"align":align,"italic":false,"tracking":0.0,"lineHeight":1.15})
}
pub fn catalogue(family:&str,settings:bool)->Result<Value,ApiError>{
    let mut rows=Vec::new();
    match family{
        "font"=>for (name,weights) in FONTS{
            rows.push(json!({"id":name,"name":name,"weights":weights,"family":"font","tool":"batch_edit",
                "field":"style.fontFamily","gpuSourceSupported":true,"note":"Use an exact listed weight; deployed worker still needs validation."}));
        },
        "text-position"=>for (id,x,y) in ANCHORS{
            let mut row=json!({"id":id,"name":id,"family":"text-position","tool":"batch_edit","action":"text_edit",
                "note":"Anchor is block center relative to frame center. Choose shorter text for side anchors; inspect safe margins."});
            if settings{row["transform"]=json!({"offsetX":x,"offsetY":y});}
            rows.push(row);
        },
        "text-motion"=>for id in MOTIONS{
            let mut row=json!({"id":id,"name":id,"family":"text-motion","tool":"batch_edit","action":"text_edit",
                "note":"Keys are normalized clip time. Rebase offset keys to chosen anchor; preserve unrelated authored keys."});
            if settings{row["keys"]=json!(motion(id,0.0,0.0));}
            rows.push(row);
        },
        "text-highlight"=>{
            for (id,color,plate,stroke) in [
                ("gold-fill","#F6C648","",0.003),("gold-block","#151515","#F6C648",0.0),
                ("white-on-red","#FFFFFF","#B51D35",0.0),("white-on-navy","#FFFFFF","#18273B",0.0),
                ("white-outline","#FFFFFF","",0.006),("soft-white","#FFFFFF","",0.0)] {
                let mut row=json!({"id":id,"name":id,"family":"text-highlight","tool":"batch_edit",
                    "action":"text_edit","note":"Apply to a separate editable keyword title for mixed typography. Not inline rich text."});
                if settings{row["style"]=json!({"color":color,"background":plate,"strokeWidth":stroke,
                    "strokeColor":"#101018","shadow":plate.is_empty(),"maxWidth":0.0,"maxHeight":0.0,
                    "backgroundRadius":0.006,"backgroundPaddingX":0.014,"backgroundPaddingY":0.008});}
                rows.push(row);
            }
            let mut row=json!({"id":"stacked-keyword","name":"Stacked headline + highlighted keyword",
                "family":"text-highlight","tool":"batch_edit","action":"text_add",
                "note":"Create two titles on different unlocked overlay tracks at identical start/duration; set content separately. Native independent layers, not inline spans."});
            if settings{row["layers"]=json!([
                {"role":"headline","style":{"fontFamily":"Inter","fontWeight":700,"fontSize":0.052,"color":"#FFFFFF","background":"","maxWidth":0.0},"transform":{"offsetX":0.0,"offsetY":-0.065},"keys":motion("fade",0.0,-0.065)},
                {"role":"keyword","style":{"fontFamily":"Montserrat","fontWeight":900,"fontSize":0.095,"color":"#F6C648","background":"","maxWidth":0.0},"transform":{"offsetX":0.0,"offsetY":0.055},"keys":motion("push-in",0.0,0.055)}
            ]);}
            rows.push(row);
        },
        "text-decoration"|"text-backdrop"=>{
            let backdrop=family=="text-backdrop";
            let presets=if backdrop{["soft-gradient","feathered-shadow","localized-vignette"]}else{["textured-underline","double-brush-stroke","rough-underline"]};
            for (index,id) in presets.iter().enumerate(){
                let mut row=json!({"id":id,"name":id,"family":family,"tool":"batch_edit","action":"text_edit",
                    "note":"Local title effect; adjust normalized width, height/thickness, spacing, offsetX/Y, opacity, feather and color. Null clears the effect."});
                if settings{
                    let mut a=if backdrop{concat_project::model::TextAccent::backdrop()}else{concat_project::model::TextAccent::default()};
                    a.kind=index as u8+1;
                    let field=if backdrop{"backdrop"}else{"decoration"};
                    row["style"]=json!({(field):a});
                }
                rows.push(row);
            }
        },
        "text-hierarchy"=>{
            for (id,name,primary_font,primary_weight,primary_size,secondary_font,secondary_size) in [
                ("editorial","Editorial headline","Montserrat",800,0.075,"Inter",0.034),
                ("sports","Sports headline","Anton",400,0.085,"Hanken Grotesk",0.036),
                ("documentary","Documentary headline","Inter",900,0.065,"Hanken Grotesk",0.038),
            ]{
                let mut row=json!({"id":format!("hierarchy.{id}"),"name":name,"family":"text-hierarchy",
                    "tool":"batch_edit","action":"text_add","groupAction":"text_group",
                    "note":"Create two editable titles on separate free overlay tracks at the same start/duration. Set both contents and offsets; use text_group with their returned IDs. Independent styles; spacing is the difference of offsets."});
                if settings{row["layers"]=json!([
                    {"role":"primary","style":{"fontFamily":primary_font,"fontWeight":primary_weight,"fontSize":primary_size,"color":"#FFFFFF","align":"center","maxWidth":0.42,"maxHeight":0.0,"background":"","strokeWidth":0.002,"shadow":true},"transform":{"offsetX":0.0,"offsetY":-0.065}},
                    {"role":"secondary","style":{"fontFamily":secondary_font,"fontWeight":400,"fontSize":secondary_size,"color":"#F6C648","align":"center","maxWidth":0.42,"maxHeight":0.0,"background":"","strokeWidth":0.0,"shadow":true},"transform":{"offsetX":0.0,"offsetY":0.045}}
                ]);}
                rows.push(row);
            }
        },
        "typography"=>{
            let layouts=[("center","fade"),("bottom-center","slide-up"),("middle-left","slide-right"),
                ("middle-right","slide-left"),("top-center","slide-down"),("center","push-in")];
            for look in LOOKS{
                for (index,(anchor,animation)) in layouts.iter().enumerate(){
                    let (_,x,y)=ANCHORS.iter().find(|(name,_,_)|name==anchor).copied().expect("known anchor");
                    let id=format!("type.{}.{}",look.id,index+1);
                    let mut row=json!({"id":id,"name":format!("{} / {} / {}",look.id,anchor,animation),
                        "family":"typography","tool":"batch_edit","action":"text_edit","anchor":anchor,"animation":animation,
                        "note":"Copy settings to a native text operation; keep content/timing. On text_edit set replaceMotion:true to replace old motion deliberately. Use short labels for side positions."});
                    if settings{row["style"]=style(look,anchor);row["transform"]=json!({"offsetX":x,"offsetY":y,"scale":1.0,"rotation":0.0});row["keys"]=json!(motion(animation,x,y));}
                    rows.push(row);
                }
            }
        },
        _=>return Err(ApiError::invalid("Unknown typography family")),
    }
    Ok(json!(rows))
}
/// Rank fixed-size text bounds against protected rectangles supplied by the
/// caller after inspecting actual frames. All coordinates are frame fractions.
/// Does not run face recognition or infer unobserved subjects.
pub fn placement(args:&Value)->Result<Value,ApiError>{
    fn fraction(v:&Value,min:f64,max:f64)->Result<f64,ApiError>{
        v.as_f64().filter(|n|n.is_finite()&&*n>=min&&*n<=max)
            .ok_or_else(||ApiError::invalid("Invalid normalized placement coordinate"))
    }
    let w=fraction(&args["width"],0.01,0.98)?;
    let h=fraction(&args["height"],0.01,0.98)?;
    let margin=match args.get("margin"){Some(v)=>fraction(v,0.0,0.2)?,None=>0.05};
    if w+2.0*margin>1.0||h+2.0*margin>1.0{
        return Err(ApiError::invalid("Text bounds exceed the safe frame; resize or wrap"));
    }
    let frames=args["protectedFrames"].as_array().filter(|a|!a.is_empty()&&a.len()<=32)
        .ok_or_else(||ApiError::invalid("Provide inspected frame exclusions"))?;
    let mut protected=Vec::new();
    for frame in frames{
        let time=frame["time"].as_f64().filter(|n|n.is_finite()&&*n>=0.0&&*n<=14400.0)
            .ok_or_else(||ApiError::invalid("Invalid inspected frame time"))?;
        let regions=frame["regions"].as_array().filter(|a|a.len()<=32)
            .ok_or_else(||ApiError::invalid("Invalid protected regions"))?;
        let mut boxes=Vec::new();
        for r in regions{
            let x=fraction(&r["x"],0.0,1.0)?;let y=fraction(&r["y"],0.0,1.0)?;
            let rw=fraction(&r["width"],0.001,1.0)?;let rh=fraction(&r["height"],0.001,1.0)?;
            if x+rw>1.0000001||y+rh>1.0000001{return Err(ApiError::invalid("Protected region exceeds frame"));}
            boxes.push((x,y,rw,rh));
        }
        protected.push((time,boxes));
    }
    let left=margin;let right=1.0-margin-w;let top=margin;let bottom=1.0-margin-h;
    let mut ranked=Vec::new();
    for (id,x,y) in [
        ("top-left",left,top),("top-right",right,top),("bottom-left",left,bottom),("bottom-right",right,bottom),
        ("middle-left",left,(1.0-h)/2.0),("middle-right",right,(1.0-h)/2.0),
        ("top-center",(1.0-w)/2.0,top),("bottom-center",(1.0-w)/2.0,bottom),
    ]{
        let mut max_overlap=0.0_f64;let mut sum=0.0;let mut affected=0;
        for (_,regions) in &protected{
            let overlap=regions.iter().map(|&(rx,ry,rw,rh)|
                ((x+w).min(rx+rw)-x.max(rx)).max(0.0)*((y+h).min(ry+rh)-y.max(ry)).max(0.0)
            ).sum::<f64>().min(w*h)/(w*h);
            max_overlap=max_overlap.max(overlap);sum+=overlap;
            if overlap>1e-9{affected+=1;}
        }
        ranked.push((max_overlap,sum,affected,json!({"id":id,"bounds":{"x":x,"y":y,"width":w,"height":h},
            "transform":{"offsetX":x+w/2.0-0.5,"offsetY":y+h/2.0-0.5},"style":{"align":"center","maxWidth":w},
            "maxOverlap":max_overlap,"affectedFrames":affected})));
    }
    ranked.sort_by(|a,b|a.0.total_cmp(&b.0).then_with(||a.1.total_cmp(&b.1)).then_with(||a.2.cmp(&b.2)));
    let safe=ranked[0].0<=1e-9;
    let best=if safe{ranked[0].3.clone()}else{Value::Null};
    Ok(json!({"recommended":best,"candidates":ranked.into_iter().map(|r|r.3).collect::<Vec<_>>(),
        "safe":safe,"inspectedFrames":protected.len(),"scope":"caller-supplied frame exclusions only; verify composited title bounds after application",
        "note":if safe{"Apply the native transform with centered alignment, then preview."}else{"All positions overlap protected content; resize, shorten, or omit the title."}}))
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn catalogue_has_48_unique_executable_looks(){
        let data=catalogue("typography",true).unwrap();
        let rows=data.as_array().unwrap();
        assert_eq!(rows.len(),48);
        let mut ids=std::collections::HashSet::new();
        for row in rows {
            assert!(ids.insert(row["id"].as_str().unwrap()));
            let style:concat_project::model::TextStyle=serde_json::from_value(row["style"].clone()).unwrap();
            assert!(FONTS.iter().any(|(name,w)|*name==style.font_family&&w.contains(&(style.font_weight as u16))));
            assert_eq!(style.max_width,0.0);
            assert!(row["keys"].as_array().unwrap().len()<=128);
        }
    }
    #[test]fn placement_refuses_overlap_and_prefers_clear_corners(){
        let args=json!({"width":0.3,"height":0.2,"margin":0.05,"protectedFrames":[{"time":0,"regions":[{"x":0.0,"y":0.0,"width":0.5,"height":0.5}]}]});
        let result=placement(&args).unwrap();
        assert_eq!(result["safe"],true);assert_ne!(result["recommended"]["id"],"top-left");
        let full=json!({"width":0.3,"height":0.2,"protectedFrames":[{"time":0,"regions":[{"x":0.0,"y":0.0,"width":1.0,"height":1.0}]}]});
        let result=placement(&full).unwrap();assert_eq!(result["safe"],false);assert!(result["recommended"].is_null());
        assert_eq!(catalogue("text-hierarchy",true).unwrap().as_array().unwrap().len(),3);
    }
    #[test]fn nine_positions_and_layered_keyword(){
        assert_eq!(catalogue("text-position",true).unwrap().as_array().unwrap().len(),9);
        let rows=catalogue("text-highlight",true).unwrap();
        assert_eq!(rows.as_array().unwrap().last().unwrap()["layers"].as_array().unwrap().len(),2);
    }
}
