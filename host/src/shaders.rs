//! Single-pass GLES 2.0 shaders for the game host (`solhost`).
//!
//! Designed for the VideoCore IV (Raspberry Pi Zero 2 W) and Mali GPUs:
//! - `Clean` (`FS` / `FS_SMOOTH`): sharp bandlimited bilinear pixels (1–2 texture reads).
//! - `Upscale` (`VS_UPSCALE` + `FS_UPSCALE`): 5-tap non-dependent edge-directed corner
//!   reconstruction (branchless EPX/Scale2x + 1-screen-pixel diagonal bevel + CAS).
//! - `Crt` (`FS_CRT`): 1-read horizontal beam + luminance-adaptive parabolic scanlines +
//!   2-column aperture grille phosphor mask.
//! - `Lcd` (`FS_LCD`): 1-read handheld LCD matrix with a 1-screen-pixel 2D cell border and
//!   subtle RGB subpixel column warmth.

use glow;

/// How each pixel of the frame is drawn (Settings › Obraz › Wygląd obrazu,
/// SOLHOST_SHADER): clean, sharp pixels; upscale, reconstructed diagonal
/// edges; crt, scanlines and phosphor mask; lcd, handheld pixel grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shader {
    Clean,
    Upscale,
    Crt,
    Lcd,
}

impl Shader {
    pub fn named(word: &str) -> Shader {
        match word {
            "upscale" => Shader::Upscale,
            "crt" => Shader::Crt,
            "lcd" => Shader::Lcd,
            _ => Shader::Clean,
        }
    }

    /// Returns `(vertex_source, fragment_source, texture_filter)` for this shader, `smooth` when
    /// the frame's height is no whole multiple of its rows (Clean mixes the pixels' edges down too).
    pub fn sources(self, smooth: bool) -> (&'static str, &'static str, u32) {
        match self {
            Shader::Clean if smooth => (VS, FS_SMOOTH, glow::LINEAR),
            Shader::Clean => (VS, FS, glow::NEAREST),
            Shader::Upscale => (VS_UPSCALE, FS_UPSCALE, glow::NEAREST),
            Shader::Crt => (VS, FS_CRT, glow::LINEAR),
            Shader::Lcd => (VS, FS_LCD, glow::LINEAR),
        }
    }
}

pub const VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() {
    v_uv = a_uv;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}";

/// Vertex shader for Upscale: precomputes the four cardinal neighbour UVs so
/// all five texture reads in the fragment shader are non-dependent.
pub const VS_UPSCALE: &str = "
attribute vec2 a_pos;
attribute vec2 a_uv;
uniform vec2 u_size;
varying vec2 v_uv;
varying vec4 v_ns;
varying vec4 v_we;
void main() {
    vec2 step = 1.0 / u_size;
    v_uv = a_uv;
    v_ns = vec4(a_uv.x, a_uv.y - step.y, a_uv.x, a_uv.y + step.y);
    v_we = vec4(a_uv.x - step.x, a_uv.y, a_uv.x + step.x, a_uv.y);
    gl_Position = vec4(a_pos, 0.0, 1.0);
}";

/// The blurred background (backdrop.rs): its small picture, linearly filtered.
pub const FS_BACKDROP: &str = "
precision mediump float;
uniform sampler2D u_frame;
varying vec2 v_uv;
void main() {
    gl_FragColor = texture2D(u_frame, v_uv);
}";

/// Sharp, the frame's pixels whole multiples down: each its colour, read
/// at its centre, and within half a screen pixel of its left or right edge
/// mixed with the one there, half each right on the edge (not at a whole
/// multiple across: u_mix 0). Two reads, exact.
pub const FS: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D u_frame;
uniform vec2 u_size;
uniform vec2 u_scale;
uniform vec2 u_mix;
varying vec2 v_uv;
void main() {
    vec2 texel = v_uv * u_size;
    vec2 at = floor(texel) + 0.5;
    float off = texel.x - at.x;
    float inner = 0.5 - 0.5 / u_scale.x;
    float into = (off - clamp(off, -inner, inner)) * u_scale.x * u_mix.x;
    vec4 own = texture2D(u_frame, at / u_size);
    vec4 next = texture2D(u_frame, (at + vec2(sign(into), 0.0)) / u_size);
    gl_FragColor = mix(own, next, abs(into));
}";

/// Smooth, a height that is no whole multiple: the same edges both ways, read once where
/// linear filtering mixes the pixels across them (its weights in 256ths).
pub const FS_SMOOTH: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D u_frame;
uniform vec2 u_size;
uniform vec2 u_scale;
uniform vec2 u_mix;
varying vec2 v_uv;
void main() {
    vec2 texel = v_uv * u_size;
    vec2 at = floor(texel) + 0.5;
    vec2 off = texel - at;
    vec2 inner = 0.5 - 0.5 / u_scale;
    vec2 into = (off - clamp(off, -inner, inner)) * u_scale * u_mix;
    gl_FragColor = texture2D(u_frame, (at + into) / u_size);
}";

/// Smooth edges (Gładkie krawędzie): 5-tap non-dependent edge-directed corner
/// reconstruction with 1-screen-pixel diagonal bevel and subtle contrast-adaptive
/// sharpening. Diagonal staircases become smooth 45° slopes while horizontal and
/// vertical lines and 1-pixel checkerboard dithering remain untouched.
pub const FS_UPSCALE: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D u_frame;
uniform vec2 u_size;
uniform vec2 u_scale;
varying vec2 v_uv;
varying vec4 v_ns;
varying vec4 v_we;
void main() {
    vec3 c = texture2D(u_frame, v_uv).rgb;
    vec3 n = texture2D(u_frame, v_ns.xy).rgb;
    vec3 s = texture2D(u_frame, v_ns.zw).rgb;
    vec3 w = texture2D(u_frame, v_we.xy).rgb;
    vec3 e = texture2D(u_frame, v_we.zw).rgb;
    vec2 off = fract(v_uv * u_size) - 0.5;
    vec3 v_nb = off.y < 0.0 ? n : s;
    vec3 h_nb = off.x < 0.0 ? w : e;
    const vec3 luma = vec3(0.299, 0.587, 0.114);
    float lc = dot(c, luma);
    float ln = dot(n, luma);
    float ls = dot(s, luma);
    float lw = dot(w, luma);
    float le = dot(e, luma);
    float lv = off.y < 0.0 ? ln : ls;
    float ov = abs(lc - (off.y < 0.0 ? ls : ln));
    float oh = abs(lc - (off.x < 0.0 ? le : lw));
    float opp = lv < lc ? min(ov, oh) : max(ov, oh);
    float d_diag = dot(abs(v_nb - h_nb), vec3(1.0));
    float d_cv   = dot(abs(c - v_nb), vec3(1.0));
    float is_corner = step(d_diag, 0.08) * step(0.08, d_cv) * step(opp, 0.04);
    float bevel = clamp((abs(off.x) + abs(off.y) - 0.5) * min(u_scale.x, u_scale.y) * 0.7 + 0.5, 0.0, 1.0);
    gl_FragColor = vec4(mix(c, 0.5 * (v_nb + h_nb), is_corner * bevel), 1.0);
}";

/// CRT TV (Kineskop CRT): single-read bandlimited horizontal beam with
/// luminance-adaptive parabolic scanlines (bright pixels bloom across scanline
/// gaps) and a subtle two-column aperture grille phosphor mask.
pub const FS_CRT: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D u_frame;
uniform vec2 u_size;
uniform vec2 u_scale;
varying vec2 v_uv;
void main() {
    vec2 texel = v_uv * u_size;
    vec2 at = floor(texel) + 0.5;
    vec2 off = texel - at;
    float inner = max(0.5 - 0.9 / u_scale.x, 0.0);
    float into = (off.x - clamp(off.x, -inner, inner)) / max(1.0 - 2.0 * inner, 0.001);
    vec3 col = texture2D(u_frame, vec2(at.x + into, at.y) / u_size).rgb;
    float luma = dot(col, vec3(0.299, 0.587, 0.114));
    float y = 2.0 * off.y;
    float beam = 1.0 - (y * y) * mix(0.65, 0.20, luma);
    float p = fract(gl_FragCoord.x * 0.5) - 0.5;
    vec3 mask = vec3(1.0 + p * 0.12, 1.0 - p * 0.08, 1.0 + p * 0.12);
    gl_FragColor = vec4(clamp(col * beam * mask * 1.12, 0.0, 1.0), 1.0);
}";

/// LCD grid (Matryca LCD): single-read handheld pixel matrix with a crisp
/// 1-screen-pixel inter-pixel cell border on both axes and subtle RGB subpixel
/// column warmth.
pub const FS_LCD: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D u_frame;
uniform vec2 u_size;
uniform vec2 u_scale;
varying vec2 v_uv;
void main() {
    vec2 texel = v_uv * u_size;
    vec2 at = floor(texel) + 0.5;
    vec2 off = texel - at;
    vec2 inner = 0.5 - 0.5 / u_scale;
    vec2 into = (off - clamp(off, -inner, inner)) * u_scale;
    vec3 col = texture2D(u_frame, (at + into) / u_size).rgb;
    vec2 cell = clamp((0.5 - abs(off)) * u_scale - 0.25, 0.0, 1.0);
    float grid = mix(0.72, 1.0, cell.x * cell.y);
    vec3 sub = vec3(1.0 - 0.05 * off.x, 1.0, 1.0 + 0.05 * off.x);
    gl_FragColor = vec4(col * grid * sub, 1.0);
}";
