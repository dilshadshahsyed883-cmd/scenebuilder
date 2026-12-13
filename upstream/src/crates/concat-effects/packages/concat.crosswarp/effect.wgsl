struct Params { intensity: f32, }
fn blend(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    let aw = a.a*(1.0-t); let bw = b.a*t; let alpha = aw+bw;
    if (alpha <= 0.000001) { return vec4<f32>(0.0); }
    return vec4<f32>((a.rgb*aw+b.rgb*bw)/alpha,alpha);
}
fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    let p = clamp(progress,0.0,1.0);
    if (p <= 0.0) { return from_at(uv); }
    if (p >= 1.0) { return to_at(uv); }
    let k = clamp(params.intensity/100.0,0.0,1.0);
    let envelope = sin(p*3.14159265359)*k*0.55;
    let a_uv = vec2<f32>(0.5+(uv.x-0.5)*(1.0+envelope),0.5+(uv.y-0.5)*(1.0-envelope));
    let b_uv = vec2<f32>(0.5+(uv.x-0.5)*(1.0-envelope),0.5+(uv.y-0.5)*(1.0+envelope));
    return blend(from_at(clamp(a_uv,vec2<f32>(0.0),vec2<f32>(1.0))),to_at(clamp(b_uv,vec2<f32>(0.0),vec2<f32>(1.0))),p);
}
