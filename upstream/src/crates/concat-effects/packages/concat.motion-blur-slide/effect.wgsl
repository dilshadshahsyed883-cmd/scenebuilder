// Native professional transition; CUDA counterpart uses the existing transition kernel.
struct Params { intensity: f32, speed: f32, direction: f32, softness: f32 }
fn pro_encode(c: vec4<f32>) -> vec4<f32> { return vec4<f32>(to_display(c.rgb),c.a); }
fn pro_decode(c: vec4<f32>) -> vec4<f32> { return vec4<f32>(from_display(c.rgb),c.a); }
fn pro_mix(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    let aw=a.a*(1.0-t); let bw=b.a*t; let alpha=aw+bw;
    return vec4<f32>((a.rgb*aw+b.rgb*bw)/max(alpha,0.0000001),alpha);
}
fn pro_from(uv: vec2<f32>) -> vec4<f32> { return pro_encode(from_at(clamp(uv,vec2<f32>(0.0),vec2<f32>(1.0)))); }
fn pro_to(uv: vec2<f32>) -> vec4<f32> { return pro_encode(to_at(clamp(uv,vec2<f32>(0.0),vec2<f32>(1.0)))); }
fn pro_slide(uv: vec2<f32>, shift: f32, edge: f32) -> vec4<f32> {
    var dir=vec2<f32>(1.0,0.0);
    var axis=uv.x;
    if params.direction==1.0 { dir=vec2<f32>(-1.0,0.0); axis=1.0-uv.x; }
    else if params.direction==2.0 { dir=vec2<f32>(0.0,1.0); axis=uv.y; }
    else if params.direction==3.0 { dir=vec2<f32>(0.0,-1.0); axis=1.0-uv.y; }
    let a=pro_from(uv+dir*shift); let b=pro_to(uv+dir*(shift-1.0));
    return pro_mix(a,b,clamp((axis+shift-1.0)/edge+0.5,0.0,1.0));
}
fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    let p=pow(clamp(progress,0.0,1.0),1.0/params.speed);
    if p<=0.0 { return from_at(uv); }
    if p>=1.0 { return to_at(uv); }
    let t=p*p*(3.0-2.0*p);
    let k=clamp(params.intensity*0.01,0.0,1.0);
    let radius=0.035*k*params.softness*4.0*p*(1.0-p);
    let edge=max(0.0001,radius*0.35);
    let a=pro_slide(uv,clamp(t-radius,0.0,1.0),edge);
    let b=pro_slide(uv,clamp(t+radius,0.0,1.0),edge);
    return pro_decode(pro_mix(pro_slide(uv,t,edge),pro_mix(a,b,0.5),0.6));
}
