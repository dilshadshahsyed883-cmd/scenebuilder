struct Params { direction: f32, softness: f32 }

fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    if progress <= 0.0 { return from_at(uv); }
    if progress >= 1.0 { return to_at(uv); }
    let p = smoothstep(0.0, 1.0, progress);
    var coord: f32;
    if (params.direction < 0.5) {
        coord = uv.x;
    } else if (params.direction < 1.5) {
        coord = 1.0 - uv.x;
    } else if (params.direction < 2.5) {
        coord = 1.0 - uv.y;
    } else {
        coord = uv.y;
    }
    let soft = max(params.softness * 0.003, 0.001);
    let m = smoothstep(p - soft, p + soft, coord);
    let a = from_at(uv);
    let b = to_at(uv);
    let wa = a.a * m;
    let wb = b.a * (1.0 - m);
    let alpha = wa + wb;
    return vec4<f32>((a.rgb * wa + b.rgb * wb) / max(alpha, 0.0000001), alpha);
}
