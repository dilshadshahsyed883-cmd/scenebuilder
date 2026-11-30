// Native professional transition; CUDA counterpart uses the existing transition kernel.
struct Params { speed: f32 }
fn pro_encode(c: vec4<f32>) -> vec4<f32> { return vec4<f32>(to_display(c.rgb),c.a); }
fn pro_decode(c: vec4<f32>) -> vec4<f32> { return vec4<f32>(from_display(c.rgb),c.a); }
fn pro_mix(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    let aw=a.a*(1.0-t); let bw=b.a*t; let alpha=aw+bw;
    return vec4<f32>((a.rgb*aw+b.rgb*bw)/max(alpha,0.0000001),alpha);
}
fn pro_from(uv: vec2<f32>) -> vec4<f32> { return pro_encode(from_at(clamp(uv,vec2<f32>(0.0),vec2<f32>(1.0)))); }
fn pro_to(uv: vec2<f32>) -> vec4<f32> { return pro_encode(to_at(clamp(uv,vec2<f32>(0.0),vec2<f32>(1.0)))); }
fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    let p=pow(clamp(progress,0.0,1.0),1.0/params.speed);
    if p<=0.0 { return from_at(uv); }
    if p>=1.0 { return to_at(uv); }
    return pro_decode(pro_mix(pro_from(uv),pro_to(uv),p));
}
