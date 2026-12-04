struct Params {
    strength: f32,
    motion_x: f32,
    motion_y: f32,
    motion_zoom: f32,
    motion_angle: f32,
    canvas_aspect: f32,
    stretch_ratio: f32,
}
fn effect(uv: vec2<f32>) -> vec4<f32> {
    let angle = radians(params.motion_angle);
    if (max(max(abs(params.motion_x),abs(params.motion_y)),max(abs(params.motion_zoom),abs(angle))) < 1e-7) {
        return sample(uv);
    }
    let ar = frame.size.x / frame.size.y;
    let fit = max(vec2<f32>(1.0), vec2<f32>(params.canvas_aspect/ar, ar/params.canvas_aspect));
    let delta = vec2<f32>(params.motion_x,params.motion_y)*fit;
    var sum = vec4<f32>(0.0);
    for (var k:i32 = 0; k<17; k++) {
        let t = f32(k-8)/16.0;
        let a = -angle*t;
        let p = (uv-vec2<f32>(0.5)-delta*t)*vec2<f32>(ar,1.0);
        // Conjugate rotation by the authored non-uniform stretch. Rotating
        // unstretched source coordinates gives the wrong shutter trajectory.
        let ratio = max(params.stretch_ratio,0.01);
        let q = vec2<f32>(p.x*cos(a)-p.y*sin(a)/ratio,p.x*sin(a)*ratio+p.y*cos(a))*exp(-params.motion_zoom*t);
        // Composite Simpson integration of a uniform centered exposure.
        // The 17 existing taps are retained; endpoints no longer receive
        // the same integration weight as interior exposure intervals.
        var weight = 2.0;
        if (k % 2 == 1) { weight = 4.0; }
        if (k == 0 || k == 16) { weight = 1.0; }
        sum += weight * sample_premultiplied(q/vec2<f32>(ar,1.0)+vec2<f32>(0.5));
    }
    let avg=sum/48.0;
    return vec4<f32>(avg.rgb/max(avg.a,1e-6),avg.a);
}
