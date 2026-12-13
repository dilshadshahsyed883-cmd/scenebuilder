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
    let e = sin(p*3.14159265359);
    let scale = 1.0-0.38*e;
    let a_center = 0.5-0.65*e;
    let b_center = 0.5+0.65*e;
    var a_uv = vec2<f32>(0.5+(uv.x-a_center)/scale,0.5+(uv.y-0.45)/scale);
    var b_uv = vec2<f32>(0.5+(uv.x-b_center)/scale,0.5+(uv.y-0.45)/scale);
    let reflected = uv.y > 0.82;
    if (reflected) { a_uv.y = 1.0-(uv.y-0.82)/scale; b_uv.y = a_uv.y; }
    var a = vec4<f32>(0.0); var b = vec4<f32>(0.0);
    if (all(a_uv >= vec2<f32>(0.0)) && all(a_uv <= vec2<f32>(1.0))) { a = from_at(a_uv); }
    if (all(b_uv >= vec2<f32>(0.0)) && all(b_uv <= vec2<f32>(1.0))) { b = to_at(b_uv); }
    if (reflected) { let reflection = max(0.0,1.0-(uv.y-0.82)/0.18)*0.25; a.a *= reflection; b.a *= reflection; }
    let cards = blend(a,b,p);
    return blend(blend(from_at(uv),to_at(uv),p),cards,k*e);
}
