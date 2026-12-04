// Pulp Retro Film: native preview uses the same color constants as the CUDA worker.
fn effect(uv: vec2<f32>) -> vec4<f32> {
    let source = sample(uv);
    // Preserve light above SDR white after grading the bounded range.
    let highlight = max(source.rgb - vec3<f32>(1.0), vec3<f32>(0.0));
    var rgb = source.rgb - highlight;
    rgb = rgb + (rgb - min(soften(uv, 1.0), vec3<f32>(1.0))) * 0.320000;
    rgb = (rgb * exp2(0.000000) - vec3<f32>(0.5)) * 1.270000
        + vec3<f32>(0.5 + -0.035000);
    let luminance = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    rgb = mix(vec3<f32>(luminance), rgb, 0.730000);
    rgb.r = rgb.r * (1.0 + 0.25 * 0.460000);
    rgb.b = rgb.b * (1.0 - 0.25 * 0.460000);
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) + highlight, source.a);
}
