// Native professional transition; CUDA counterpart uses the existing transition kernel.
struct Params { intensity: f32, speed: f32 }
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
    let t=p*p*(3.0-2.0*p);
    let k=clamp(params.intensity*0.01,0.0,1.0);
    let a=pro_from(vec2<f32>(0.5)+(uv-vec2<f32>(0.5))/(1.0+0.45*k*t));
    let b=pro_to(vec2<f32>(0.5)+(uv-vec2<f32>(0.5))/(1.0+0.45*k*(1.0-t)));
    return pro_decode(pro_mix(a,b,t));
}
