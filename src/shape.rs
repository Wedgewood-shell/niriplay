//! Anti-aliased rounded rectangles drawn with SDL's triangle renderer.
//!
//! SDL's 2D renderer only draws sharp rectangles. These helpers build a
//! triangle fan with a one-pixel alpha feather, optionally textured, so cards
//! and panels can have rounded corners over a moving video background.

use sdl3::{
    pixels::{Color, FColor},
    render::{FPoint, FRect, Texture, Vertex, WindowCanvas},
};
use std::f32::consts::FRAC_PI_2;

/// Corner radii in the order top-left, top-right, bottom-right, bottom-left.
pub type Radii = [f32; 4];

const STEPS: usize = 8;
const FEATHER: f32 = 0.9;

pub const fn all(radius: f32) -> Radii {
    [radius; 4]
}

pub const fn bottom(radius: f32) -> Radii {
    [0., 0., radius, radius]
}

/// Points around the rectangle, grown by `grow` (negative shrinks).
fn ring(r: FRect, radii: Radii, grow: f32) -> Vec<FPoint> {
    let limit = (r.w.min(r.h) / 2.).max(0.);
    let mut points = Vec::with_capacity(4 * (STEPS + 1));
    for (corner, radius) in radii.into_iter().enumerate() {
        let radius = radius.clamp(0., limit);
        let (cx, cy) = match corner {
            0 => (r.x + radius, r.y + radius),
            1 => (r.x + r.w - radius, r.y + radius),
            2 => (r.x + r.w - radius, r.y + r.h - radius),
            _ => (r.x + radius, r.y + r.h - radius),
        };
        let reach = (radius + grow).max(0.);
        let start = FRAC_PI_2 * (corner as f32 + 2.);
        for step in 0..=STEPS {
            let angle = start + FRAC_PI_2 * step as f32 / STEPS as f32;
            points.push(FPoint::new(
                cx + reach * angle.cos(),
                cy + reach * angle.sin(),
            ));
        }
    }
    points
}

fn tint(col: Color, alpha: f32) -> FColor {
    FColor::RGBA(
        f32::from(col.r) / 255.,
        f32::from(col.g) / 255.,
        f32::from(col.b) / 255.,
        f32::from(col.a) / 255. * alpha,
    )
}

/// A texture plus the part of it (in texels) to stretch over the shape.
pub struct Image<'t, 'a> {
    pub texture: &'t Texture<'a>,
    pub crop: FRect,
}

pub fn fill(
    c: &mut WindowCanvas,
    r: FRect,
    radii: Radii,
    col: Color,
    image: Option<Image<'_, '_>>,
) {
    if r.w <= 0. || r.h <= 0. {
        return;
    }
    let inner = ring(r, radii, 0.);
    let outer = ring(r, radii, FEATHER);
    let n = inner.len();
    let dims = image.as_ref().map(|i| {
        let q = i.texture.query();
        (q.width as f32, q.height as f32)
    });
    let uv = |p: FPoint| match (&image, dims) {
        (Some(i), Some((tw, th))) => {
            let u = i.crop.x + ((p.x - r.x) / r.w).clamp(0., 1.) * i.crop.w;
            let v = i.crop.y + ((p.y - r.y) / r.h).clamp(0., 1.) * i.crop.h;
            FPoint::new(u / tw, v / th)
        }
        _ => FPoint::new(0., 0.),
    };
    let solid = tint(col, 1.);
    let clear = tint(col, 0.);
    let mut vertices = Vec::with_capacity(1 + 2 * n);
    let middle = FPoint::new(r.x + r.w / 2., r.y + r.h / 2.);
    vertices.push(Vertex {
        position: middle,
        color: solid,
        tex_coord: uv(middle),
    });
    for &p in &inner {
        vertices.push(Vertex {
            position: p,
            color: solid,
            tex_coord: uv(p),
        });
    }
    for &p in &outer {
        vertices.push(Vertex {
            position: p,
            color: clear,
            tex_coord: uv(p),
        });
    }
    let mut indices: Vec<u16> = Vec::with_capacity(n * 9);
    for i in 0..n {
        let j = (i + 1) % n;
        let (a, b) = (1 + i as u16, 1 + j as u16);
        let (oa, ob) = ((1 + n + i) as u16, (1 + n + j) as u16);
        indices.extend_from_slice(&[0, a, b, a, oa, ob, a, ob, b]);
    }
    let _ = c.render_geometry(&vertices, image.map(|i| i.texture), indices.as_slice());
}

/// A border `width` thick that sits inside `r`.
pub fn stroke(c: &mut WindowCanvas, r: FRect, radii: Radii, col: Color, width: f32) {
    if r.w <= width * 2. || r.h <= width * 2. {
        return;
    }
    let half = FEATHER / 2.;
    let rings = [
        (ring(r, radii, half), 0.),
        (ring(r, radii, -half), 1.),
        (ring(r, radii, -width + half), 1.),
        (ring(r, radii, -width - half), 0.),
    ];
    let n = rings[0].0.len();
    let mut vertices = Vec::with_capacity(4 * n);
    for (points, alpha) in &rings {
        for &p in points {
            vertices.push(Vertex {
                position: p,
                color: tint(col, *alpha),
                tex_coord: FPoint::new(0., 0.),
            });
        }
    }
    let mut indices: Vec<u16> = Vec::with_capacity(n * 18);
    for band in 0..3 {
        for i in 0..n {
            let j = (i + 1) % n;
            let a = (band * n + i) as u16;
            let b = (band * n + j) as u16;
            let (x, y) = (a + n as u16, b + n as u16);
            indices.extend_from_slice(&[a, x, y, a, y, b]);
        }
    }
    let _ = c.render_geometry(&vertices, None, indices.as_slice());
}

/// A cheap soft drop shadow made of stacked translucent layers.
pub fn shadow(c: &mut WindowCanvas, r: FRect, radius: f32, spread: f32, strength: u8) {
    const LAYERS: usize = 7;
    for layer in 0..LAYERS {
        let t = (layer as f32 + 1.) / LAYERS as f32;
        let grow = spread * (1. - t) + 2.;
        let grown = FRect::new(
            r.x - grow,
            r.y - grow + spread * 0.55,
            r.w + grow * 2.,
            r.h + grow * 2.,
        );
        let alpha = (f32::from(strength) / LAYERS as f32 * 0.9).max(1.) as u8;
        fill(
            c,
            grown,
            all(radius + grow),
            Color::RGBA(0, 0, 0, alpha),
            None,
        );
    }
}
