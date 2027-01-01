//! Bicubic patch evaluation in model space. Bernstein polynomials and the
//! Cox-de Boor recurrence are evaluated with host floats; the GE's internal
//! fixed point interpolation rounding is not yet reproduced bit for bit.

use super::{Fragment, Ge, GeError, Layout, Memory, ModelVertex, Pipeline, inside_clip};

#[derive(Clone, Copy)]
struct Weight {
    value: [f32; 4],
    derivative: [f32; 4],
    parameter: f32,
}

fn parameter(step: usize, divisions: usize) -> f32 {
    // The parameter grid has eight fractional bits and rounds toward the
    // middle, so odd subdivision counts remain symmetric about the patch.
    let fixed = if 2 * step <= divisions {
        256 * step / divisions
    } else {
        256 - 256 * (divisions - step) / divisions
    };
    fixed as f32 / 256.0
}

fn bezier_weight(t: f32) -> Weight {
    let s = 1.0 - t;
    Weight {
        value: [s * s * s, 3.0 * t * s * s, 3.0 * t * t * s, t * t * t],
        derivative: [
            -3.0 * s * s,
            3.0 * s * (1.0 - 3.0 * t),
            3.0 * t * (2.0 - 3.0 * t),
            3.0 * t * t,
        ],
        parameter: t,
    }
}

fn spline_weight(points: usize, edge: u32, segment: usize, t: f32) -> Weight {
    let segments = points - 3;
    let knots: Vec<f32> = (0..points + 4)
        .map(|i| {
            if edge & 1 != 0 && i < 3 {
                0.0
            } else if edge & 2 != 0 && i > points {
                segments as f32
            } else {
                i as f32 - 3.0
            }
        })
        .collect();
    let parameter = segment as f32 + t;
    fn basis(knots: &[f32], i: usize, degree: usize, t: f32, last: usize) -> f32 {
        if degree == 0 {
            return if (t >= knots[i] && t < knots[i + 1])
                || (t == knots[knots.len() - 1] && i == last)
            {
                1.0
            } else {
                0.0
            };
        }
        let left = knots[i + degree] - knots[i];
        let right = knots[i + degree + 1] - knots[i + 1];
        let mut result = 0.0;
        if left > 0.0 {
            result += (t - knots[i]) / left * basis(knots, i, degree - 1, t, last);
        }
        if right > 0.0 {
            result +=
                (knots[i + degree + 1] - t) / right * basis(knots, i + 1, degree - 1, t, last);
        }
        result
    }
    let value =
        std::array::from_fn(|index| basis(&knots, segment + index, 3, parameter, points - 1));
    let derivative = std::array::from_fn(|index| {
        let i = segment + index;
        let left = knots[i + 3] - knots[i];
        let right = knots[i + 4] - knots[i + 1];
        let mut value = 0.0;
        if left > 0.0 {
            value += 3.0 / left * basis(&knots, i, 2, parameter, points - 1);
        }
        if right > 0.0 {
            value -= 3.0 / right * basis(&knots, i + 1, 2, parameter, points - 1);
        }
        value
    });
    Weight {
        value,
        derivative,
        parameter,
    }
}

fn evaluate(
    control: &[ModelVertex; 16],
    u: Weight,
    v: Weight,
    uv: bool,
    reverse: bool,
) -> ModelVertex {
    let mut out = ModelVertex::default();
    let mut du = [0.0; 3];
    let mut dv = [0.0; 3];
    for row in 0..4 {
        for col in 0..4 {
            let point = control[row * 4 + col];
            let weight = u.value[col] * v.value[row];
            for channel in 0..4 {
                out.position[channel] += point.position[channel] * weight;
                out.color[channel] += point.color[channel] * weight;
            }
            for axis in 0..2 {
                out.uv[axis] += point.uv[axis] * weight;
            }
            for axis in 0..3 {
                du[axis] += point.position[axis] * u.derivative[col] * v.value[row];
                dv[axis] += point.position[axis] * u.value[col] * v.derivative[row];
            }
        }
    }
    out.position[3] = 1.0;
    out.color = out.color.map(|channel| channel.round().clamp(0.0, 255.0));
    if !uv {
        out.uv = [u.parameter, v.parameter];
    }
    // Control-point normals are ignored by the patch unit. Lighting and
    // environment mapping receive the normal of the evaluated surface.
    for axis in 0..3 {
        let j = (axis + 1) % 3;
        let k = (axis + 2) % 3;
        out.normal[axis] = (du[j] * dv[k] - du[k] * dv[j]) * if reverse { -1.0 } else { 1.0 };
    }
    out
}

pub(super) fn draw(
    ge: &mut Ge,
    memory: &mut Memory,
    spline: bool,
    value: u32,
) -> Result<(), GeError> {
    let nu = value as usize & 255;
    let nv = (value >> 8) as usize & 255;
    if nu < 4 || nv < 4 {
        return Err(GeError::Invalid(
            "patch requires at least four control points per axis",
        ));
    }
    if !spline && (!(nu - 1).is_multiple_of(3) || !(nv - 1).is_multiple_of(3)) {
        return Err(GeError::Invalid(
            "Bezier control point counts must be 3*N+1",
        ));
    }
    if ge.registers[0x26] & 1 != 0 {
        return Err(ge.unsupported("patch culling"));
    }
    let primitive = ge.registers[0x37] & 3;
    if primitive == 3 {
        return Err(ge.unsupported("patch primitive type"));
    }
    let udiv = (ge.registers[0x36] as usize & 127).max(1);
    let vdiv = ((ge.registers[0x36] >> 8) as usize & 127).max(1);
    let patches_u = if spline { nu - 3 } else { (nu - 1) / 3 };
    let patches_v = if spline { nv - 3 } else { (nv - 1) / 3 };
    if patches_u * patches_v * (udiv + 1) * (vdiv + 1) > 1_048_576 {
        return Err(ge.unsupported("patch tessellation above renderer resource limit"));
    }
    let layout = Layout::new(ge)?;
    let pipeline = Pipeline::new(ge, memory, layout.through)?;
    // Decode all inputs before drawing, so a truncated control grid cannot
    // leave half a surface in the framebuffer.
    let mut points = Vec::with_capacity(nu * nv);
    for index in 0..nu * nv {
        let index = match layout.index_bytes {
            1 => usize::from(memory.read_u8(ge.index_address.wrapping_add(index as u32))?),
            2 => usize::from(memory.read_u16(ge.index_address.wrapping_add(index as u32 * 2))?),
            4 => {
                (memory.read_u32(ge.index_address.wrapping_add(index as u32 * 4))? & 0xffff)
                    as usize
            }
            _ => index,
        };
        points.push(layout.decode(ge, memory, index)?);
    }
    let weights = |count, edge, patches, divisions| -> Vec<Vec<Weight>> {
        (0..patches)
            .map(|segment| {
                (0..=divisions)
                    .map(|step| {
                        let t = parameter(step, divisions);
                        if spline {
                            spline_weight(count, edge, segment, t)
                        } else {
                            let mut weight = bezier_weight(t);
                            weight.parameter += segment as f32;
                            weight
                        }
                    })
                    .collect()
            })
            .collect()
    };
    let uw = weights(nu, (value >> 16) & 3, patches_u, udiv);
    let vw = weights(nv, (value >> 18) & 3, patches_v, vdiv);
    let mut pixels = 0;
    let mut primitives = 0;
    for (pv, vweights) in vw.iter().enumerate() {
        for (pu, uweights) in uw.iter().enumerate() {
            let start = if spline {
                pv * nu + pu
            } else {
                pv * 3 * nu + pu * 3
            };
            let control = std::array::from_fn(|index| points[start + (index / 4) * nu + index % 4]);
            let mut vertices = Vec::with_capacity((udiv + 1) * (vdiv + 1));
            for &v in vweights {
                for &u in uweights {
                    let model = evaluate(
                        &control,
                        u,
                        v,
                        layout.uv.is_some(),
                        ge.registers[0x38] & 1 != 0,
                    );
                    vertices.push(layout.transform(ge, model)?);
                }
            }
            for y in 0..vdiv {
                for x in 0..udiv {
                    let i = y * (udiv + 1) + x;
                    let [a, b, c, d] = [
                        vertices[i],
                        vertices[i + 1],
                        vertices[i + udiv + 1],
                        vertices[i + udiv + 2],
                    ];
                    match primitive {
                        0 => {
                            pixels += pipeline.triangle(memory, [a, c, b])?;
                            pixels += pipeline.triangle(memory, [b, c, d])?;
                            primitives += 2;
                        }
                        1 => {
                            for (a, b) in [(a, c), (c, b), (b, d)] {
                                pixels += pipeline.line(memory, a, b)?;
                            }
                            primitives += 3;
                        }
                        _ => {
                            for vertex in [a, c, b, b, c, d] {
                                if !layout.through && !inside_clip(vertex) {
                                    continue;
                                }
                                if let Some(vertex) = pipeline.screen(vertex) {
                                    pixels += u64::from(pipeline.pixel(
                                        memory,
                                        vertex.position[0].floor() as i32,
                                        vertex.position[1].floor() as i32,
                                        Fragment::from_vertex(vertex),
                                    )?);
                                }
                                primitives += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    ge.advance_vertices(&layout, nu * nv);
    ge.stats.draw_calls += 1;
    ge.stats.primitives += primitives;
    ge.stats.pixels += pixels;
    Ok(())
}
