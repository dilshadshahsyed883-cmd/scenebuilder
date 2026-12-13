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
    let radius = sin(p*3.14159265359)*k*0.08;
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 9; i += 1) {
        let tap = f32(i)/8.0-0.5;
        let at = clamp(uv+vec2<f32>(tap*radius,0.0),vec2<f32>(0.0),vec2<f32>(1.0));
        let c = blend(from_at(at),to_at(at),p);
        sum += vec4<f32>(c.rgb*c.a,c.a)/9.0;
    }
    if (sum.a <= 0.000001) { return vec4<f32>(0.0); }
    return vec4<f32>(sum.rgb/sum.a,sum.a);
}
