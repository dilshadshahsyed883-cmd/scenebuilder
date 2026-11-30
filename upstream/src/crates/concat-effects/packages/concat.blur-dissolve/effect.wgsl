// Native professional transition; CUDA counterpart uses the existing transition kernel.
struct Params { intensity: f32, speed: f32, softness: f32 }
fn pro_encode(c: vec4<f32>) -> vec4<f32> { return vec4<f32>(to_display(c.rgb),c.a); }
fn pro_decode(c: vec4<f32>) -> vec4<f32> { return vec4<f32>(from_display(c.rgb),c.a); }
fn pro_mix(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    let aw=a.a*(1.0-t); let bw=b.a*t; let alpha=aw+bw;
    return vec4<f32>((a.rgb*aw+b.rgb*bw)/max(alpha,0.0000001),alpha);
}
fn pro_from(uv: vec2<f32>) -> vec4<f32> { return pro_encode(from_at(clamp(uv,vec2<f32>(0.0),vec2<f32>(1.0)))); }
fn pro_to(uv: vec2<f32>) -> vec4<f32> { return pro_encode(to_at(clamp(uv,vec2<f32>(0.0),vec2<f32>(1.0)))); }
fn pro_blur_from(uv: vec2<f32>, d: vec2<f32>) -> vec4<f32> {
    let h=pro_mix(pro_from(uv+vec2<f32>(d.x,0.0)),pro_from(uv-vec2<f32>(d.x,0.0)),0.5);
    let v=pro_mix(pro_from(uv+vec2<f32>(0.0,d.y)),pro_from(uv-vec2<f32>(0.0,d.y)),0.5);
    return pro_mix(pro_from(uv),pro_mix(h,v,0.5),0.6);
}
fn pro_blur_to(uv: vec2<f32>, d: vec2<f32>) -> vec4<f32> {
    let h=pro_mix(pro_to(uv+vec2<f32>(d.x,0.0)),pro_to(uv-vec2<f32>(d.x,0.0)),0.5);
    let v=pro_mix(pro_to(uv+vec2<f32>(0.0,d.y)),pro_to(uv-vec2<f32>(0.0,d.y)),0.5);
    return pro_mix(pro_to(uv),pro_mix(h,v,0.5),0.6);
}
fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    let p=pow(clamp(progress,0.0,1.0),1.0/params.speed);
    if p<=0.0 { return from_at(uv); }
    if p>=1.0 { return to_at(uv); }
    let k=clamp(params.intensity*0.01,0.0,1.0);
    let radius=0.018*k*params.softness*4.0*p*(1.0-p);
    let d=vec2<f32>(radius,radius*frame.size.x/max(frame.size.y,1.0));
    return pro_decode(pro_mix(pro_blur_from(uv,d),pro_blur_to(uv,d),p));
}
