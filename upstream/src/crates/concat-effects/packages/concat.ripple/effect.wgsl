struct Params {
    intensity: f32,
    amplitude: f32,
    frequency: f32,
    decay: f32,
}

fn ripple_mix(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    let aw = a.a * (1.0 - t);
    let bw = b.a * t;
    let alpha = aw + bw;
    var rgb = vec3<f32>(0.0);
    if (alpha > 0.0) {
        rgb = (a.rgb * aw + b.rgb * bw) / alpha;
    }
    return vec4<f32>(rgb, alpha);
}

fn transition(uv: vec2<f32>, progress: f32) -> vec4<f32> {
    let p = clamp(progress, 0.0, 1.0);
    if (p <= 0.0) {
        return from_at(uv);
    }
    if (p >= 1.0) {
        return to_at(uv);
    }

    let aspect = frame.size.x / frame.size.y;
    let radial = vec2<f32>((uv.x - 0.5) * aspect, uv.y - 0.5);
    let radius = length(radial);
    var sample_uv = uv;

    if (radius > 0.000001) {
        let direction = radial / radius;
        let phase = (radius - p * 0.55) * params.frequency * 6.28318530718;
        let envelope = (1.0 - p) * exp(-radius * params.decay * 2.0);
        let displacement = sin(phase) * params.amplitude
            * (params.intensity / 100.0) * envelope;
        sample_uv += vec2<f32>(
            direction.x * displacement / (frame.size.y * aspect),
            direction.y * displacement / frame.size.y,
        );
    }

    let outgoing = from_at(clamp(sample_uv, vec2<f32>(0.0), vec2<f32>(1.0)));
    let incoming = to_at(uv);
    let reveal = p * p * (3.0 - 2.0 * p);
    return ripple_mix(outgoing, incoming, reveal);
}
