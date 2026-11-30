struct Params {
    strength: f32,
    motionX: f32,
    motionY: f32,
    motionZoom: f32,
    motionAngle: f32,
    canvasAspect: f32,
}
fn effect(uv: vec2<f32>) -> vec4<f32> {
    let angle = radians(params.motionAngle);
    if (max(max(abs(params.motionX),abs(params.motionY)),max(abs(params.motionZoom),abs(angle))) < 1e-7) {
        return sample(uv);
    }
    let ar = frame.size.x / frame.size.y;
    let fit = max(vec2<f32>(1.0), vec2<f32>(params.canvasAspect/ar, ar/params.canvasAspect));
    let delta = vec2<f32>(params.motionX,params.motionY)*fit;
    var sum = vec4<f32>(0.0);
    for (var k:i32 = 0; k<17; k++) {
        let t = f32(k-8)/16.0;
        let a = -angle*t;
        let p = (uv-vec2<f32>(0.5)-delta*t)*vec2<f32>(ar,1.0);
        let q = vec2<f32>(p.x*cos(a)-p.y*sin(a),p.x*sin(a)+p.y*cos(a))*exp(-params.motionZoom*t);
        sum += sample_premultiplied(q/vec2<f32>(ar,1.0)+vec2<f32>(0.5));
    }
    let avg=sum/17.0;
    return vec4<f32>(avg.rgb/max(avg.a,1e-6),avg.a);
}
