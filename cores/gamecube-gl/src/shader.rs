//! The fragment shader for a GX pixel pipeline: the TEV's integer arithmetic as `Gx::shade` has it
//! (itself after Dolphin's software renderer and PixelShaderGen), the alpha test, fog and the Z
//! texture. A program is made for each distinct configuration (`ShaderKey`); what changes from draw
//! to draw without changing the code (constants, reference values, sizes) is in uniforms.

use gamecube::gx::{Gx, RenderContext, TevArith};
use std::fmt::Write;

/// One TEV stage as the code depends on it.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct StageKey {
    command: u32,
    coord: u8,
    map: u8,
    ras_mode: u8,
    tex_enabled: bool,
    c_sel: [u8; 4],
    a_sel: [u8; 4],
    arith_c: ArithKey,
    arith_a: ArithKey,
    ras_swap: [u8; 4],
    tex_swap: [u8; 4],
    dest_c: u8,
    dest_a: u8,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct ArithKey {
    left: u8,
    subtract: bool,
    rounding: i16,
    bias_shifted: i16,
    right_shift: u8,
    clamp_0_255: bool,
    compare_mode: bool,
    compare_submode: u8,
    compare_equal: bool,
}

impl ArithKey {
    fn new(a: &TevArith) -> ArithKey {
        ArithKey {
            left: a.left as u8,
            subtract: a.subtract,
            rounding: a.rounding as i16,
            bias_shifted: a.bias_shifted as i16,
            right_shift: a.right_shift as u8,
            clamp_0_255: a.clamp_0_255,
            compare_mode: a.compare_mode,
            compare_submode: a.compare_submode as u8,
            compare_equal: a.compare_equal,
        }
    }
}

/// Everything a program's code depends on.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct ShaderKey {
    texgens: u8,
    stages: Vec<StageKey>,
    indirect: Vec<(u8, u8, u8, u8)>,
    alpha: Option<(u8, u8, u8)>,
    early_depth: bool,
    /// The fog: its function, orthographic or not, whether the range table adjusts it.
    fog: Option<(u8, bool, bool)>,
    /// The Z texture: its operation (1 add, 2 replace) and format.
    z_texture: Option<(u8, u8)>,
    logic: Option<u8>,
    const_alpha: bool,
    /// The constant alpha replaces what is stored, while blending takes the TEV's alpha: dual source.
    dual_source: bool,
    /// The maps with mipmaps: filtered by the GPU even where the program compares texture values.
    mipmapped: u8,
}

impl ShaderKey {
    pub fn new(ctx: &RenderContext, gx: &Gx) -> ShaderKey {
        let stages = ctx.stages[..=ctx.num_stages]
            .iter()
            .map(|s| StageKey {
                command: s.command,
                coord: s.coord as u8,
                map: s.map as u8,
                ras_mode: s.ras_mode as u8,
                tex_enabled: s.tex_enabled,
                c_sel: s.c_sel,
                a_sel: s.a_sel,
                arith_c: ArithKey::new(&s.arith_c),
                arith_a: ArithKey::new(&s.arith_a),
                ras_swap: s.ras_swap.map(|v| v as u8),
                tex_swap: s.tex_swap.map(|v| v as u8),
                dest_c: s.dest_c as u8,
                dest_a: s.dest_a as u8,
            })
            .collect();
        let control = gx.bp[0xf1];
        ShaderKey {
            texgens: ctx.texgens as u8,
            stages,
            indirect: ctx.indirect_descs[..ctx.indirect_count].iter().map(|d| (d.0 as u8, d.1 as u8, d.2 as u8, d.3 as u8)).collect(),
            alpha: (!ctx.alpha_always_pass).then_some((ctx.alpha_func0 as u8, ctx.alpha_func1 as u8, ctx.alpha_op as u8)),
            early_depth: ctx.early_depth_update,
            fog: ctx.fog_active.then_some((((control >> 21) & 7) as u8, (control >> 20) & 1 != 0, gx.bp[0xe8] & (1 << 10) != 0)),
            z_texture: (ctx.z_texture != 0).then_some((ctx.z_texture as u8, (gx.bp[0xf5] & 3) as u8)),
            logic: match ctx.blend_op {
                gamecube::gx::BlendOp::Logic(f) => Some(f as u8),
                _ => None,
            },
            const_alpha: ctx.const_alpha.is_some(),
            dual_source: dual_source(ctx),
            // Only of the maps it reads: the rest vary from draw to draw without changing the code.
            mipmapped: ctx.stages[..=ctx.num_stages]
                .iter()
                .filter(|stage| stage.tex_enabled)
                .fold(0, |bits, stage| if ctx.textures[stage.map & 7].filter != 0 { bits | 1 << (stage.map & 7) } else { bits }),
        }
    }
}

/// Whether a draw's constant alpha must not reach the blend: it replaces the stored alpha, while the
/// blend factors take the TEV's (`Gx::fragment` applies it after the blend).
pub fn dual_source(ctx: &RenderContext) -> bool {
    ctx.const_alpha.is_some()
        && match ctx.blend_op {
            gamecube::gx::BlendOp::Blend { src_fn, dst_fn, subtract: false } => [src_fn, dst_fn].iter().any(|f| matches!(f, 4 | 5)),
            _ => false,
        }
}

/// What an EFB copy to a texture holds, texel by texel: what the texture unit would decode from the
/// bytes `Gx::copy_to_texture` writes in that format.
pub const EFB_COPY: &str = "#version 310 es
precision highp float;
precision highp int;
layout(binding = 0) uniform highp sampler2D u_source;
uniform ivec2 u_origin;
uniform ivec2 u_efb_size;
uniform int u_span;
uniform int u_format;
uniform bool u_intensity;
uniform bool u_depth;
uniform bool u_rgba6;
layout(location = 0) out vec4 o;

int six(int v) { return ((v >> 2) << 2) | (v >> 6); }
int e3(int v) { return (v << 5) | (v << 2) | (v >> 1); }
int e4(int v) { return v * 17; }
int e5(int v) { return (v << 3) | (v >> 2); }
int e6(int v) { return (v << 2) | (v >> 4); }

ivec4 pixel(ivec2 at) {
    if (u_depth) {
        int z = min(int(texelFetch(u_source, at, 0).r * 16777215.0 + 0.5), 16777215);
        return ivec4((z >> 16) & 255, (z >> 8) & 255, z & 255, 255);
    }
    ivec4 c = ivec4(texelFetch(u_source, at, 0) * 255.0 + 0.5);
    if (u_rgba6) {
        return ivec4(six(c.r), six(c.g), six(c.b), six(c.a));
    }
    return ivec4(c.rgb, 255);
}

void main() {
    ivec2 cell = ivec2(gl_FragCoord.xy);
    ivec4 sum = ivec4(0);
    for (int dy = 0; dy < u_span; dy++) {
        for (int dx = 0; dx < u_span; dx++) {
            sum += pixel(min(u_origin + cell * u_span + ivec2(dx, dy), u_efb_size - ivec2(1)));
        }
    }
    ivec4 t = sum / (u_span * u_span);
    int red = (u_intensity && !u_depth) ? (4096 + 66 * t.r + 129 * t.g + 25 * t.b) >> 8 : t.r;
    ivec4 v;
    switch (u_format) {
    case 0: v = ivec4(e4(red >> 4)); break;
    case 2: v = ivec4(ivec3(e4(red >> 4)), e4(t.a >> 4)); break;
    case 3: v = ivec4(ivec3(red), t.a); break;
    case 4: v = ivec4(e5(t.r >> 3), e6(t.g >> 2), e5(t.b >> 3), 255); break;
    case 5:
        if (t.a >= 224) {
            v = ivec4(e5(t.r >> 3), e5(t.g >> 3), e5(t.b >> 3), 255);
        } else {
            v = ivec4(e4(t.r >> 4), e4(t.g >> 4), e4(t.b >> 4), e3(t.a >> 5));
        }
        break;
    case 6: v = t; break;
    case 7: v = ivec4(t.a); break;
    case 9: v = ivec4(t.g); break;
    case 10: v = ivec4(t.b); break;
    case 11: v = ivec4(ivec3(red), t.g); break;
    case 12: v = ivec4(ivec3(t.g), t.b); break;
    default: v = ivec4(red); break;
    }
    o = vec4(v) / 255.0;
}
";

/// An EFB copy in an intensity format read through a palette: u_step is what one index is worth.
pub const PALETTED_COPY: &str = "#version 310 es
precision highp float;
precision highp int;
layout(binding = 0) uniform highp sampler2D u_copy;
layout(binding = 1) uniform highp sampler2D u_palette;
uniform int u_step;
layout(location = 0) out vec4 o;
void main() {
    int value = int(texelFetch(u_copy, ivec2(gl_FragCoord.xy), 0).r * 255.0 + 0.5);
    o = texelFetch(u_palette, ivec2(value / u_step, 0), 0);
}
";

/// An XFB copy: each texel of the target is a pair of pixels as RAM holds them (Y, U, Y, V), as
/// `Gx::copy` encodes them.
pub const XFB_COPY: &str = "#version 310 es
precision highp float;
precision highp int;
layout(binding = 0) uniform highp sampler2D u_source;
uniform ivec2 u_origin;
uniform ivec2 u_size;
uniform int u_output_height;
uniform ivec2 u_lines;
uniform ivec3 u_weights;
uniform float u_gamma;
layout(location = 0) out vec4 o;

int gamma(int v) {
    if (u_gamma == 1.0) {
        return v;
    }
    return int(clamp(pow(float(v) / 255.0, 1.0 / u_gamma) * 255.0, 0.0, 255.0));
}

int round8(int value) { return (value >> 8) + ((value >> 7) & 1); }

ivec3 yuv(int column, int line) {
    int c = clamp(column, 0, u_size.x - 1) + u_origin.x;
    int above = max(max(line - 1, 0), u_lines.x);
    int below = min(line + 1, u_lines.y - 1);
    ivec3 sum = ivec3(texelFetch(u_source, ivec2(c, above), 0).rgb * 255.0 + 0.5) * u_weights.x
        + ivec3(texelFetch(u_source, ivec2(c, line), 0).rgb * 255.0 + 0.5) * u_weights.y
        + ivec3(texelFetch(u_source, ivec2(c, below), 0).rgb * 255.0 + 0.5) * u_weights.z;
    int r = gamma(min(sum.r >> 6, 255));
    int g = gamma(min(sum.g >> 6, 255));
    int b = gamma(min(sum.b >> 6, 255));
    return ivec3(round8(66 * r + 129 * g + 25 * b), round8(-38 * r - 74 * g + 112 * b), round8(112 * r - 94 * g - 18 * b));
}

void main() {
    ivec2 cell = ivec2(gl_FragCoord.xy);
    int step = min(int(floor(float(cell.y) * float(u_size.y) / float(u_output_height) + 0.5)), u_size.y - 1);
    int line = u_origin.y + step;
    int column = cell.x * 2;
    ivec3 before = yuv(column - 1, line);
    ivec3 first = yuv(column, line);
    ivec3 second = yuv(column + 1, line);
    int u = 128 + ((before.y + 2 * first.y + second.y) >> 2);
    int v = 128 + ((before.z + 2 * first.z + second.z) >> 2);
    o = vec4(float((first.x + 16) & 255), float(u & 255), float((second.x + 16) & 255), float(v & 255)) / 255.0;
}
";

pub const VERTEX: &str = "#version 310 es
layout(location = 0) in vec4 a_position;
layout(location = 1) in vec4 a_color0;
layout(location = 2) in vec4 a_color1;
layout(location = 3) in vec3 a_tex0;
layout(location = 4) in vec3 a_tex1;
layout(location = 5) in vec3 a_tex2;
layout(location = 6) in vec3 a_tex3;
layout(location = 7) in vec3 a_tex4;
layout(location = 8) in vec3 a_tex5;
layout(location = 9) in vec3 a_tex6;
layout(location = 10) in vec3 a_tex7;
out vec4 v_color0;
out vec4 v_color1;
out vec3 v_tex0;
out vec3 v_tex1;
out vec3 v_tex2;
out vec3 v_tex3;
out vec3 v_tex4;
out vec3 v_tex5;
out vec3 v_tex6;
out vec3 v_tex7;
void main() {
    gl_Position = a_position;
    v_color0 = a_color0;
    v_color1 = a_color1;
    v_tex0 = a_tex0;
    v_tex1 = a_tex1;
    v_tex2 = a_tex2;
    v_tex3 = a_tex3;
    v_tex4 = a_tex4;
    v_tex5 = a_tex5;
    v_tex6 = a_tex6;
    v_tex7 = a_tex7;
}
";

const COMPONENT: [char; 4] = ['r', 'g', 'b', 'a'];

fn swizzle(swap: [u8; 4]) -> String {
    swap.iter().map(|&i| COMPONENT[i as usize & 3]).collect()
}

fn color_input(selector: u8, stage: usize) -> String {
    match selector {
        0 | 2 | 4 | 6 => format!("r{}.rgb", selector / 2),
        1 | 3 | 5 | 7 => format!("r{}.aaa", selector / 2),
        8 => "tex.rgb".into(),
        9 => "tex.aaa".into(),
        10 => "ras.rgb".into(),
        11 => "ras.aaa".into(),
        12 => "ivec3(255)".into(),
        13 => "ivec3(128)".into(),
        14 => format!("u_k[{stage}].rgb"),
        _ => "ivec3(0)".into(),
    }
}

fn alpha_input(selector: u8, stage: usize) -> String {
    match selector {
        0..=3 => format!("r{selector}.a"),
        4 => "tex.a".into(),
        5 => "ras.a".into(),
        6 => format!("u_k[{stage}].a"),
        _ => "0".into(),
    }
}

fn compare(function: u8, a: &str, b: &str) -> String {
    match function {
        0 => "false".into(),
        1 => format!("({a} < {b})"),
        2 => format!("({a} == {b})"),
        3 => format!("({a} <= {b})"),
        4 => format!("({a} > {b})"),
        5 => format!("({a} != {b})"),
        6 => format!("({a} >= {b})"),
        _ => "true".into(),
    }
}

/// `(R, G, B)` of a colour compare packed by its mode, as `Gx::shade`'s `pack`.
fn pack(value: &str, mode: u8, channel: usize) -> String {
    match mode {
        0 => format!("({value}.r & 255)"),
        1 => format!("(({value}.r & 255) | (({value}.g & 255) << 8))"),
        2 => format!("(({value}.r & 255) | (({value}.g & 255) << 8) | (({value}.b & 255) << 16))"),
        _ => format!("({value}.{} & 255)", COMPONENT[channel]),
    }
}

fn logic(function: u8, s: &str, d: &str) -> String {
    match function {
        0 => "ivec4(0)".into(),
        1 => format!("({s} & {d})"),
        2 => format!("({s} & ~{d})"),
        3 => s.to_string(),
        4 => format!("(~{s} & {d})"),
        5 => d.to_string(),
        6 => format!("({s} ^ {d})"),
        7 => format!("({s} | {d})"),
        8 => format!("~({s} | {d})"),
        9 => format!("~({s} ^ {d})"),
        10 => format!("~{d}"),
        11 => format!("({s} | ~{d})"),
        12 => format!("~{s}"),
        13 => format!("(~{s} | {d})"),
        14 => format!("~({s} & {d})"),
        _ => "ivec4(255)".into(),
    }
}

/// The coordinate `c` (past the generated ones: the first) divided by its q, as `Gx::triangle` does.
fn coordinate(coord: u8, texgens: u8) -> u8 {
    if coord >= texgens { 0 } else { coord }
}

pub fn fragment(key: &ShaderKey) -> String {
    let mut s = String::with_capacity(8192);
    let w = &mut s;
    let _ = writeln!(w, "#version 310 es");
    if key.logic.is_some_and(|f| gamecube::gx::logic_reads_destination(f.into())) {
        let _ = writeln!(w, "#extension GL_EXT_shader_framebuffer_fetch : require");
    }
    if key.dual_source {
        let _ = writeln!(w, "#extension GL_EXT_blend_func_extended : require");
    }
    let _ = writeln!(w, "precision highp float;\nprecision highp int;\nprecision highp sampler2D;");
    if key.early_depth && key.alpha.is_some() {
        let _ = writeln!(w, "layout(early_fragment_tests) in;");
    }
    let _ = writeln!(w, "in vec4 v_color0;\nin vec4 v_color1;");
    for i in 0..8 {
        let _ = writeln!(w, "in vec3 v_tex{i};");
    }
    for i in 0..8 {
        let _ = writeln!(w, "layout(binding = {i}) uniform sampler2D u_s{i};");
    }
    let _ = writeln!(
        w,
        "uniform ivec4 u_regs[4];\nuniform ivec4 u_k[16];\nuniform vec2 u_coord[8];\nuniform vec2 u_size[8];\nuniform float u_bias[8];\nuniform ivec2 u_alpha_ref;\nuniform int u_const_alpha;"
    );
    let _ = writeln!(w, "uniform ivec2 u_ind_e[9];\nuniform int u_ind_scale[3];");
    let _ = writeln!(w, "uniform vec2 u_fog;\nuniform ivec2 u_fog_z;\nuniform ivec3 u_fog_color;\nuniform vec3 u_fog_range;\nuniform float u_fog_k[10];");
    let _ = writeln!(w, "uniform int u_z_bias;\nuniform ivec2 u_isize[8];\nuniform ivec2 u_wrap[8];\nuniform int u_linear[8];");
    // A program that compares texture values needs them exactly as the software renderer filters
    // them: games compare 16 bits of a sampled ramp with a depth copy (Luigi's Mansion's shadows).
    let exact = key.stages.iter().any(|stage| stage.arith_c.compare_mode || stage.arith_a.compare_mode);
    if exact {
        let _ = writeln!(
            w,
            "int wrap_coord(int v, int size, int mode) {{\n    if (mode == 1) return (v % size + size) % size;\n    if (mode == 2) {{ int m = (v % (2 * size) + 2 * size) % (2 * size); return m >= size ? 2 * size - 1 - m : m; }}\n    return clamp(v, 0, size - 1);\n}}"
        );
        let mut maps = [false; 8];
        for stage in &key.stages {
            if stage.tex_enabled && (key.mipmapped >> (stage.map & 7)) & 1 == 0 {
                maps[stage.map as usize & 7] = true;
            }
        }
        for m in 0..8 {
            if maps[m] {
                let _ = writeln!(
                    w,
                    "ivec4 fetch{m}(ivec2 p) {{ return ivec4(texelFetch(u_s{m}, ivec2(wrap_coord(p.x, u_isize[{m}].x, u_wrap[{m}].x), wrap_coord(p.y, u_isize[{m}].y, u_wrap[{m}].y)), 0) * 255.0 + 0.5); }}\nivec4 sample{m}(ivec2 f) {{\n    if (u_linear[{m}] == 0) return fetch{m}(f >> 7);\n    ivec2 s = f - 64;\n    ivec2 frac = s & 127;\n    ivec2 i = s >> 7;\n    ivec4 t0 = fetch{m}(i);\n    ivec4 t1 = fetch{m}(i + ivec2(1, 0));\n    ivec4 t2 = fetch{m}(i + ivec2(0, 1));\n    ivec4 t3 = fetch{m}(i + ivec2(1, 1));\n    int w0 = (128 - frac.x) * (128 - frac.y);\n    int w1 = frac.x * (128 - frac.y);\n    int w2 = (128 - frac.x) * frac.y;\n    int w3 = frac.x * frac.y;\n    return (t0 * w0 + t1 * w1 + t2 * w2 + t3 * w3) >> 14;\n}}"
                );
            }
        }
    }
    if key.logic.is_some_and(|f| gamecube::gx::logic_reads_destination(f.into())) {
        let _ = writeln!(w, "layout(location = 0) inout vec4 o_color;");
    } else if key.dual_source {
        let _ = writeln!(w, "layout(location = 0, index = 0) out vec4 o_color;\nlayout(location = 0, index = 1) out vec4 o_blend;");
    } else {
        let _ = writeln!(w, "layout(location = 0) out vec4 o_color;");
    }
    let _ = writeln!(w, "void main() {{");
    let _ = writeln!(w, "    ivec4 r0 = u_regs[0];\n    ivec4 r1 = u_regs[1];\n    ivec4 r2 = u_regs[2];\n    ivec4 r3 = u_regs[3];");
    // The coordinates used, each s and t divided by q (kept when q is 0).
    let mut used = [false; 8];
    let mut needs_fixed = [false; 8];
    let any_indirect = !key.indirect.is_empty() || key.stages.iter().any(|stage| stage.command != 0);
    for stage in &key.stages {
        if stage.tex_enabled || any_indirect {
            used[coordinate(stage.coord, key.texgens) as usize] = true;
        }
        if stage.command != 0 || any_indirect || (exact && stage.tex_enabled) {
            needs_fixed[coordinate(stage.coord, key.texgens) as usize] = true;
        }
    }
    for &(coord, ..) in &key.indirect {
        used[coordinate(coord, key.texgens) as usize] = true;
        needs_fixed[coordinate(coord, key.texgens) as usize] = true;
    }
    for c in 0..8 {
        if used[c] {
            let _ = writeln!(w, "    vec2 c{c} = v_tex{c}.z != 0.0 ? v_tex{c}.xy / v_tex{c}.z : v_tex{c}.xy;");
        }
        if needs_fixed[c] {
            let _ = writeln!(w, "    ivec2 f{c} = ivec2(c{c} * u_coord[{c}] * 128.0);");
        }
    }
    let _ = writeln!(w, "    ivec4 ras0 = ivec4(clamp(floor(v_color0 * 255.0 + 0.5), 0.0, 255.0));");
    let _ = writeln!(w, "    ivec4 ras1 = ivec4(clamp(floor(v_color1 * 255.0 + 0.5), 0.0, 255.0));");
    let _ = writeln!(w, "    ivec4 raw_texture = ivec4(0);\n    ivec2 previous = ivec2(0);");
    // The indirect stages' samples, each at its coordinate scaled down.
    for (stage, &(coord, map, scale_s, scale_t)) in key.indirect.iter().enumerate() {
        let c = coordinate(coord, key.texgens);
        let _ = writeln!(
            w,
            "    ivec4 ind{stage} = ivec4(texture(u_s{map}, vec2(f{c}.s >> {scale_s}, f{c}.t >> {scale_t}) / 128.0 / u_size[{map}]) * 255.0 + 0.5);"
        );
    }
    for stage in key.indirect.len()..4 {
        if any_indirect {
            let _ = writeln!(w, "    ivec4 ind{stage} = ivec4(0);");
        }
    }
    let mut last = (String::new(), String::new());
    for (i, st) in key.stages.iter().enumerate() {
        let c = coordinate(st.coord, key.texgens) as usize;
        let map = st.map as usize & 7;
        let _ = writeln!(w, "    // stage {i}\n    {{");
        if st.command != 0 {
            write_indirect(w, st, c);
        } else if any_indirect {
            let _ = writeln!(w, "        ivec2 coordinate = f{c};\n        int bump = 0;\n        previous = coordinate;");
        } else {
            let _ = writeln!(w, "        int bump = 0;");
        }
        let _ = writeln!(w, "        ivec4 tex;");
        if !st.tex_enabled {
            let _ = writeln!(w, "        tex = ivec4(255);");
        } else if key.texgens == 0 {
            let _ = writeln!(w, "        tex = ivec4(0);");
        } else if exact && (key.mipmapped >> map) & 1 == 0 {
            let coordinate = if st.command != 0 { "coordinate".to_string() } else { format!("f{c}") };
            let _ = writeln!(w, "        tex = sample{map}({coordinate});\n        raw_texture = tex;");
        } else if st.command != 0 {
            let _ = writeln!(
                w,
                "        tex = ivec4(textureGrad(u_s{map}, vec2(coordinate) / 128.0 / u_size[{map}], dFdx(c{c} * u_coord[{c}] / u_size[{map}]), dFdy(c{c} * u_coord[{c}] / u_size[{map}])) * 255.0 + 0.5);\n        raw_texture = tex;"
            );
        } else {
            let _ = writeln!(w, "        tex = ivec4(texture(u_s{map}, c{c} * u_coord[{c}] / u_size[{map}], u_bias[{map}]) * 255.0 + 0.5);\n        raw_texture = tex;");
        }
        let ras = match st.ras_mode {
            0 => "ras0".to_string(),
            1 => "ras1".to_string(),
            5 => "ivec4(bump)".to_string(),
            6 => "ivec4(bump | (bump >> 5))".to_string(),
            _ => "ivec4(0)".to_string(),
        };
        let _ = writeln!(w, "        ivec4 ras = {ras}.{};", swizzle(st.ras_swap));
        let _ = writeln!(w, "        tex = tex.{};", swizzle(st.tex_swap));
        let [a, b, cc, d] = st.c_sel.map(|sel| color_input(sel, i));
        let _ = writeln!(w, "        ivec3 ca = {a};\n        ivec3 cb = {b};\n        ivec3 cc = {cc};\n        ivec3 cd = {d};\n        ivec3 color;");
        write_color_combiner(w, &st.arith_c);
        let [a, b, cc, d] = st.a_sel.map(|sel| alpha_input(sel, i));
        let _ = writeln!(w, "        int aa = {a};\n        int ab = {b};\n        int ac = {cc};\n        int ad = {d};\n        int alpha;");
        write_alpha_combiner(w, &st.arith_a);
        let _ = writeln!(w, "        r{}.rgb = color;\n        r{}.a = alpha;", st.dest_c, st.dest_a);
        let _ = writeln!(w, "        out_rgb = color;\n        out_a = alpha;\n    }}");
        last = ("out_rgb".into(), "out_a".into());
    }
    let (rgb, a) = last;
    // The declarations of out_rgb and out_a go before the stages.
    s = s.replacen("    // stage 0\n", "    ivec3 out_rgb;\n    int out_a;\n    // stage 0\n", 1);
    let w = &mut s;
    let _ = writeln!(w, "    ivec4 rgba = ivec4({rgb}, {a}) & 255;");
    if let Some((f0, f1, op)) = key.alpha {
        let a0 = compare(f0, "rgba.a", "u_alpha_ref.x");
        let a1 = compare(f1, "rgba.a", "u_alpha_ref.y");
        let pass = match op {
            0 => format!("({a0} && {a1})"),
            1 => format!("({a0} || {a1})"),
            2 => format!("({a0} != {a1})"),
            _ => format!("({a0} == {a1})"),
        };
        let _ = writeln!(w, "    if (!{pass}) discard;");
    }
    let depth_written = if let Some((op, format)) = key.z_texture {
        let value = match format {
            0 => "raw_texture.a & 255",
            1 => "((raw_texture.a & 255) << 8) | (raw_texture.r & 255)",
            _ => "((raw_texture.r & 255) << 16) | ((raw_texture.g & 255) << 8) | (raw_texture.b & 255)",
        };
        let _ = writeln!(w, "    int z_value = u_z_bias + ({value});");
        if op == 1 {
            let _ = writeln!(w, "    z_value += int(gl_FragCoord.z * 16777215.0);");
        }
        let _ = writeln!(w, "    z_value &= 0xffffff;\n    gl_FragDepth = float(z_value) / 16777215.0;");
        true
    } else {
        false
    };
    if let Some((function, orthographic, range)) = key.fog {
        let depth = if depth_written { "z_value" } else { "int(gl_FragCoord.z * 16777215.0)" };
        let _ = writeln!(w, "    int fog_depth = {depth};");
        if orthographic {
            let _ = writeln!(w, "    float eye = u_fog.x * (float(fog_depth) / 16777215.0);");
        } else {
            let _ = writeln!(w, "    float eye = u_fog.x * 16777215.0 / float(u_fog_z.x - (fog_depth >> u_fog_z.y));");
        }
        if range {
            let _ = writeln!(
                w,
                "    float offset = (floor(gl_FragCoord.x) - u_fog_range.x) / u_fog_range.y;\n    float index = clamp(9.0 - abs(offset) * 9.0, 0.0, 9.0);\n    int lower = int(index);\n    float weight = float(lower + 1) - index;\n    float k = u_fog_k[lower] * weight + u_fog_k[min(lower + 1, 9)] * (1.0 - weight);\n    eye *= sqrt(offset * offset + k * k) / k;"
            );
        }
        let _ = writeln!(w, "    float fog = clamp(eye - u_fog.y, 0.0, 1.0);");
        match function {
            4 => {
                let _ = writeln!(w, "    fog = 1.0 - pow(2.0, -8.0 * fog);");
            }
            5 => {
                let _ = writeln!(w, "    fog = 1.0 - pow(2.0, -8.0 * fog * fog);");
            }
            6 => {
                let _ = writeln!(w, "    fog = pow(2.0, -8.0 * (1.0 - fog));");
            }
            7 => {
                let _ = writeln!(w, "    fog = pow(2.0, -8.0 * (1.0 - fog) * (1.0 - fog));");
            }
            _ => {}
        }
        let _ = writeln!(w, "    int fog_weight = int(fog * 256.0);\n    rgba.rgb = (rgba.rgb * (256 - fog_weight) + (u_fog_color & 255) * fog_weight) >> 8;");
    }
    if key.dual_source {
        let _ = writeln!(w, "    o_blend = vec4(rgba) / 255.0;");
    }
    if let Some(function) = key.logic {
        if gamecube::gx::logic_reads_destination(function.into()) {
            let _ = writeln!(w, "    ivec4 dst = ivec4(o_color * 255.0 + 0.5);");
        }
        let _ = writeln!(w, "    rgba = {} & 255;", logic(function, "rgba", "dst"));
    }
    if key.const_alpha {
        let _ = writeln!(w, "    rgba.a = u_const_alpha;");
    }
    let _ = writeln!(w, "    o_color = vec4(rgba) / 255.0;\n}}");
    s
}

/// `Gx::indirect_coordinate`: this stage's coordinate and bump alpha from an indirect sample.
fn write_indirect(w: &mut String, st: &StageKey, coord: usize) {
    let command = st.command;
    let format = (command >> 2) & 3;
    let bias = if format == 0 { -128 } else { 1 };
    let shift = [0, 3, 4, 5][format as usize];
    let mut values = [String::new(), String::new(), String::new()];
    for (index, value) in values.iter_mut().enumerate() {
        let channel = 3 - index;
        let added = if command & (16 << index) != 0 { bias } else { 0 };
        *value = format!("((ind{}.{} >> {shift}) + ({added}))", command & 3, COMPONENT[channel]);
    }
    let bump_source = match (command >> 7) & 3 {
        0 => "0".to_string(),
        1 => format!("ind{}.a", command & 3),
        2 => format!("ind{}.b", command & 3),
        _ => format!("ind{}.g", command & 3),
    };
    let bump = match format {
        0 => format!("({bump_source}) & 248"),
        1 => format!("(({bump_source}) << 5) & 255"),
        2 => format!("(({bump_source}) << 4) & 255"),
        _ => format!("(({bump_source}) << 3) & 255"),
    };
    let _ = writeln!(w, "        int bump = {bump};\n        ivec2 base = f{coord};");
    let matrix = ((command >> 9) & 3) as usize;
    if matrix != 0 {
        let m = matrix - 1;
        let offset = match (command >> 11) & 3 {
            0 => format!(
                "ivec2((u_ind_e[{}].x * {} + u_ind_e[{}].x * {} + u_ind_e[{}].x * {}) >> 3, (u_ind_e[{}].y * {} + u_ind_e[{}].y * {} + u_ind_e[{}].y * {}) >> 3)",
                m * 3,
                values[0],
                m * 3 + 1,
                values[1],
                m * 3 + 2,
                values[2],
                m * 3,
                values[0],
                m * 3 + 1,
                values[1],
                m * 3 + 2,
                values[2]
            ),
            1 => format!("(base * {}) / 256", values[0]),
            2 => format!("(base * {}) / 256", values[1]),
            _ => "ivec2(0)".to_string(),
        };
        let _ = writeln!(
            w,
            "        ivec2 offset = {offset};\n        int mshift = 17 - u_ind_scale[{m}];\n        offset = mshift >= 0 ? offset >> mshift : offset << (-mshift);"
        );
    } else {
        let _ = writeln!(w, "        ivec2 offset = ivec2(0);");
    }
    let wrap = |name: &str, mode: u32| match mode {
        0 => name.to_string(),
        1..=5 => format!("({name} & {})", (256 >> (mode - 1) << 7) - 1),
        _ => "0".to_string(),
    };
    let _ = writeln!(
        w,
        "        ivec2 coordinate = ivec2({}, {}) + offset;",
        wrap("base.s", (command >> 13) & 7),
        wrap("base.t", (command >> 16) & 7)
    );
    if command & (1 << 20) != 0 {
        let _ = writeln!(w, "        coordinate += previous;");
    }
    let _ = writeln!(w, "        previous = coordinate;");
}

fn write_color_combiner(w: &mut String, a: &ArithKey) {
    let (low, high) = if a.clamp_0_255 { (0, 255) } else { (-1024, 1023) };
    if a.compare_mode {
        let mode = a.compare_submode;
        let test = if a.compare_equal { "==" } else { ">" };
        for (channel, name) in ["r", "g", "b"].iter().enumerate() {
            let _ = writeln!(
                w,
                "        color.{name} = clamp(cd.{name} + ({} {test} {} ? cc.{name} & 255 : 0), {low}, {high});",
                pack("ca", mode, channel),
                pack("cb", mode, channel)
            );
        }
    } else {
        let _ = writeln!(
            w,
            "        ivec3 cx = cc & 255;\n        cx = cx + (cx >> 7);\n        ivec3 t = (((ca & 255) * (256 - cx) + (cb & 255) * cx) << {}) + ({});\n        t = {};\n        color = clamp(((cd << {}) + ({}) + t) >> {}, {low}, {high});",
            a.left,
            a.rounding,
            if a.subtract { "-(t >> 8)" } else { "t >> 8" },
            a.left,
            a.bias_shifted,
            a.right_shift
        );
    }
}

fn write_alpha_combiner(w: &mut String, a: &ArithKey) {
    let (low, high) = if a.clamp_0_255 { (0, 255) } else { (-1024, 1023) };
    if a.compare_mode {
        let mode = a.compare_submode;
        let test = if a.compare_equal { "==" } else { ">" };
        let (left, right) = if mode == 3 { ("(aa & 255)".to_string(), "(ab & 255)".to_string()) } else { (pack("ca", mode, 0), pack("cb", mode, 0)) };
        let _ = writeln!(w, "        alpha = clamp(ad + ({left} {test} {right} ? ac & 255 : 0), {low}, {high});");
    } else {
        let _ = writeln!(
            w,
            "        int ax = ac & 255;\n        ax = ax + (ax >> 7);\n        int ta = (((aa & 255) * (256 - ax) + (ab & 255) * ax) << {}) + ({});\n        ta = {};\n        alpha = clamp(((ad << {}) + ({}) + ta) >> {}, {low}, {high});",
            a.left,
            a.rounding,
            if a.subtract { "(-ta) >> 8" } else { "ta >> 8" },
            a.left,
            a.bias_shifted,
            a.right_shift
        );
    }
}
