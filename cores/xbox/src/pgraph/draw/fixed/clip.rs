//! Clip in homogeneous space. A strip may turn into several disjoint
//! polygons, so only expand it to a triangle list if clipping is needed.

use super::{Error, Registers, Vec4, Vertex};
use super::super::assemble;

#[derive(Clone, Copy)]
enum Plane {
    Near(f32),
    Far(f32),
    Eye,
}

impl Plane {
    fn distance(self, v: &Vertex) -> f32 {
        let [_, _, z, w] = v.position;
        match self {
            Plane::Near(min) => z - min * w,
            Plane::Far(max) => max * w - z,
            Plane::Eye => w - f32::MIN_POSITIVE,
        }
    }

    /// Traverse a crossing edge in a consistent direction on both adjacent
    /// triangles so they produce the same intersection after quantization.
    fn crossing(self, inside: &Vertex, outside: &Vertex) -> Vertex {
        let d = self.distance(inside);
        let t = d / (d - self.distance(outside));
        let mix = |a: Vec4, b: Vec4| std::array::from_fn(|i| a[i] + t * (b[i] - a[i]));
        let mut position = mix(inside.position, outside.position);
        match self {
            Plane::Near(z) | Plane::Far(z) => position[2] = z * position[3],
            Plane::Eye => position[3] = f32::MIN_POSITIVE,
        }
        Vertex {
            position,
            point_size: inside.point_size,
            diffuse: mix(inside.diffuse, outside.diffuse),
            specular: mix(inside.specular, outside.specular),
            fog: inside.fog + t * (outside.fog - inside.fog),
            textures: std::array::from_fn(|i| mix(inside.textures[i], outside.textures[i])),
        }
    }

    fn cut(self, src: &[Vertex], dst: &mut Vec<Vertex>) {
        dst.clear();
        let Some(mut prev) = src.last() else { return };
        let mut d = self.distance(prev);
        for next in src {
            let e = self.distance(next);
            if d > 0.0 && e < 0.0 {
                dst.push(self.crossing(prev, next));
            } else if d < 0.0 && e > 0.0 {
                dst.push(self.crossing(next, prev));
            }
            if e >= 0.0 {
                dst.push(*next);
            }
            prev = next;
            d = e;
        }
    }
}

fn clip(primitive: u32, vertices: Vec<Vertex>, planes: &[Plane]) -> Result<(u32, Vec<Vertex>), Error> {
    let inside = |v: &Vertex| planes.iter().all(|p| p.distance(v) >= 0.0);
    if vertices.iter().all(inside) {
        return Ok((primitive, vertices));
    }
    if primitive == 1 {
        return Ok((primitive, vertices.into_iter().filter(inside).collect()));
    }
    let indices = assemble(primitive, vertices.len())?;
    let mut list = Vec::new();
    let mut a = Vec::with_capacity(6);
    let mut b = Vec::with_capacity(6);
    for triangle in indices {
        let points = triangle.map(|i| &vertices[i]);
        if points.iter().any(|v| v.position.iter().any(|c| !c.is_finite())) {
            continue;
        }
        if planes.iter().any(|p| points.iter().all(|v| p.distance(v) < 0.0)) {
            continue;
        }
        a.clear();
        a.extend(points.into_iter().copied());
        for plane in planes {
            if a.iter().any(|v| plane.distance(v) < 0.0) {
                plane.cut(&a, &mut b);
                std::mem::swap(&mut a, &mut b);
            }
        }
        for i in 2..a.len() {
            list.extend([a[0], a[i - 1], a[i]]);
        }
    }
    Ok((5, list))
}

pub(super) fn project(
    r: &Registers,
    primitive: u32,
    vertices: Vec<Vertex>,
) -> Result<(u32, Vec<Vertex>), Error> {
    let control = r.get(0x1d78);
    let min = r.float(0x0394);
    let max = r.float(0x0398);
    let clamp = match (control >> 4) & 15 {
        0 => false,
        1 => true,
        _ => return Err(Error::Unsupported("vertex depth clamp mode")),
    };
    if (clamp || control & 1 != 0) && !(min <= max) {
        return Err(Error::InvalidGeometry("invalid vertex depth range"));
    }
    let planes = [Plane::Near(min), Plane::Far(max), Plane::Eye];
    let first = if !clamp && control & 1 != 0 { 0 } else { 2 };
    let (primitive, mut vertices) = clip(primitive, vertices, &planes[first..])?;
    let offset = [r.float(0x0a20), r.float(0x0a24)];
    for v in &mut vertices {
        let [x, y, z, w] = v.position;
        // The viewport bias precedes the four fractional screen bits.
        let screen = |c: f32, bias: f32| ((c / w + bias) * 16.0).trunc() / 16.0;
        let depth = if clamp { (z / w).clamp(min, max) } else { z / w };
        v.position = [screen(x, offset[0]), screen(y, offset[1]), depth, w];
    }
    Ok((primitive, vertices))
}
