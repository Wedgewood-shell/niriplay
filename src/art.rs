use crate::config::Rgb;
use anyhow::Result;
use image::{ImageReader, RgbaImage, imageops::FilterType};
use std::{
    f32::consts::TAU,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

pub const W: u32 = 720;
pub const H: u32 = 432;

pub struct ArtJob {
    pub index: usize,
    pub accent: Rgb,
    pub path: Option<PathBuf>,
}

pub fn worker() -> (Sender<ArtJob>, Receiver<(usize, RgbaImage)>) {
    let (send, jobs) = mpsc::channel::<ArtJob>();
    let (finished, recv) = mpsc::channel();
    thread::spawn(move || {
        for job in jobs {
            if finished.send((job.index, image(job))).is_err() {
                break;
            }
        }
    });
    (send, recv)
}

fn image(job: ArtJob) -> RgbaImage {
    if let Some(path) = job.path.as_deref() {
        match load(path) {
            Ok(img) => return img,
            Err(e) => eprintln!("niriplay: artwork {}: {e:#}", path.display()),
        }
    }
    generated(job.index as u32, job.accent)
}

fn load(path: &Path) -> Result<RgbaImage> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader
        .decode()?
        .resize_to_fill(W, H, FilterType::Triangle)
        .to_rgba8())
}

fn noise(x: u32, y: u32, seed: u32) -> f32 {
    let h = x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263) ^ seed.wrapping_mul(115_261);
    let h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    ((h ^ (h >> 16)) & 65535) as f32 / 65535.
}

fn ink(distance: f32, width: f32) -> f32 {
    (1. - distance.abs() / width).max(0.)
}

fn generated(seed: u32, accent: Rgb) -> RgbaImage {
    let Rgb(r, g, b) = accent;
    RgbaImage::from_fn(W, H, |px, py| {
        let x = px as f32 / H as f32 - 0.96;
        let y = py as f32 / H as f32 - 0.51;
        let rad = x.hypot(y);
        let a = y.atan2(x);
        let grid =
            (ink(((x + 0.013) * 14.).sin(), 0.048) + ink(((y + 0.011) * 14.).sin(), 0.048)) * 0.032;
        let mut light = (0.82 - rad).max(0.).powi(2) * 0.34 + grid;
        let mut white = 0.;
        match seed % 5 {
            0 | 4 => {
                let (sin, cos) = if seed.is_multiple_of(5) {
                    (0.45, 0.893)
                } else {
                    (-0.64, 0.769)
                };
                let ox = x * cos - y * sin;
                let oy = (x * sin + y * cos) * 3.7;
                let ring = ox.hypot(oy);
                let disk = if seed.is_multiple_of(5) { 0.265 } else { 0.22 };
                if rad < disk {
                    let wave = (y * 132. + x * 23. + rad * 18. + a.sin() * 4.).sin();
                    light += 0.095 + (0.58 - y - x * 0.3) * (0.19 + wave * 0.045);
                    light += ink(rad - disk, 0.013) * (0.36 - y);
                }
                let rings = (ring - 0.29) * (0.58 - ring);
                if rings > 0. && (rad > disk || oy > 0.) {
                    light += (0.2 + 0.14 * (ring * 220.).sin()) * (rings * 44.).min(1.);
                    light += ink(ring - 0.48, 0.004) * 0.28;
                }
                light += ink(rad - 0.381, 0.003) * (0.2 + 0.13 * (a * 8.).sin());
                light += ink(rad - 0.422, 0.002) * 0.16 * ((a * 84.).sin() > 0.3) as u8 as f32;
                white += ink(rad - disk, 0.003) * (0.27 - y).max(0.) * 0.45;
            }
            1 => {
                let horizon = 0.07;
                let depth = (y - horizon).max(0.);
                if y > horizon {
                    let lane = x / (0.045 + depth * 1.7);
                    light += ink((lane * 13.).sin(), 0.095) * 0.23;
                    light += ink(((1. / (depth + 0.049)) * 5.7).sin(), 0.18) * 0.21;
                } else {
                    let sun = x.hypot(y + 0.11);
                    let cut = (y * 166.).sin();
                    light += if sun < 0.245 && cut > -0.4 {
                        0.27 + (-y) * 1.42
                    } else {
                        0.
                    };
                    light += ink(sun - 0.245, 0.007) * 0.46;
                }
                light += ink(y - horizon, 0.016) * 0.31;
            }
            2 => {
                for i in 0..7 {
                    let k = i as f32;
                    let peak = 0.1 + k * 0.055
                        - 0.43 * (1. - (x + (k * 7.).sin() * 0.38).abs() * 1.7).max(0.);
                    let peak = peak
                        + (x * (18. + k * 1.8) + k * 2.7).sin() * 0.036
                        + (x * 59. + k).sin() * 0.015;
                    light += ink(y - peak, 0.008) * (0.32 - k * 0.025);
                    if y > peak {
                        light += 0.026;
                    }
                }
                light += ink(x.hypot(y + 0.14) - 0.32, 0.004) * 0.36;
            }
            _ => {
                let wave = rad + 0.055 * (a * 3. + rad * 9.).sin();
                light += ink((wave * 126.).sin(), 0.24) * (0.36 - rad * 0.25).max(0.);
                light += (0.19 - rad).max(0.) * 1.2;
                light += ink(wave - 0.227, 0.006) * 0.41;
            }
        }
        let dots = noise(px, py, seed);
        if dots > 0.997 && (rad > 0.3 || seed % 5 == 3) {
            white += (dots - 0.997) * 150.;
        }
        let cross = (x.abs() < 0.002 && y.abs() < 0.025) || (y.abs() < 0.002 && x.abs() < 0.025);
        if cross {
            light += 0.28;
        }
        let edge = ((0.54 - (y * 0.65).hypot(x * 0.57)) * 3.).clamp(0.34, 1.);
        let c = |v: u8, base: f32| {
            (base + (light * f32::from(v) + white * 255.) * edge + dots * 5.).clamp(0., 255.) as u8
        };
        image::Rgba([c(r, 8.), c(g, 14.), c(b, 23.), 255])
    })
}

pub fn fade_pixels() -> Vec<u8> {
    (0..256)
        .flat_map(|i| {
            let t = (i as f32 / 255. * 1.26).clamp(0., 1.);
            [255, 255, 255, ((1. - t * t * (3. - 2. * t)) * 255.) as u8]
        })
        .collect()
}

pub fn activity_phase(seconds: f32) -> f32 {
    (seconds * TAU * 0.48).sin() * 0.5 + 0.5
}
