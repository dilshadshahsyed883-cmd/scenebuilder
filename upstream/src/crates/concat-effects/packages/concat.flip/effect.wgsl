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
    let face = abs(cos(p*3.14159265359));
    let face_uv = vec2<f32>(0.5+(uv.x-0.5)/max(face,0.00001),uv.y);
    var turned = vec4<f32>(0.0);
    if (face_uv.x >= 0.0 && face_uv.x <= 1.0 && face > 0.00001) {
        if (p < 0.5) { turned = from_at(face_uv); } else { turned = to_at(face_uv); }
        turned = vec4<f32>(turned.rgb*(0.55+0.45*face),turned.a);
    }
    return blend(blend(from_at(uv),to_at(uv),p),turned,k);
}
