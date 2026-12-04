use crate::config::Rgb;
use anyhow::Result;
use image::{
    ImageReader, RgbaImage,
    codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder},
    imageops::{self, FilterType},
};
use std::{
    collections::hash_map::DefaultHasher,
    env,
    f32::consts::TAU,
    fs,
    hash::{Hash, Hasher},
    io::BufWriter,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Size of generated (placeholder) art.
pub const W: u32 = 720;
pub const H: u32 = 432;
pub const BACKDROP_W: u32 = 1920;
pub const BACKDROP_H: u32 = 1200;
const COVER: u32 = 512;
const HERO: (u32, u32) = (1920, 1200);
const LOGO: (u32, u32) = (1024, 384);
/// Bump when thumbnail contents or layout change, so old cache files are ignored.
const CACHE_VERSION: u8 = 2;
const CACHE_MAX_AGE: Duration = Duration::from_secs(60 * 24 * 3600);

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum Kind {
    Cover,
    Hero,
    Logo,
}

pub struct ArtJob {
    pub kind: Kind,
    pub index: usize,
    /// Colour for the generated placeholder when there is no cover.
    pub accent: Rgb,
    pub path: Option<PathBuf>,
}

pub struct Art {
    pub kind: Kind,
    pub index: usize,
    /// None when a hero or logo could not be loaded.
    pub image: Option<RgbaImage>,
    /// Dominant colour of a real cover.
    pub accent: Option<Rgb>,
}

pub fn worker() -> (Sender<ArtJob>, Receiver<Art>) {
    let (send, jobs) = mpsc::channel::<ArtJob>();
    let (finished, recv) = mpsc::channel();
    thread::spawn(move || {
        prune_cache();
        for job in jobs {
            if finished.send(render(job)).is_err() {
                break;
            }
        }
    });
    (send, recv)
}

fn render(job: ArtJob) -> Art {
    let (kind, index) = (job.kind, job.index);
    let mode = match kind {
        Kind::Cover => Mode::Square(COVER),
        Kind::Hero => Mode::Fill(HERO.0, HERO.1),
        Kind::Logo => Mode::Fit(LOGO.0, LOGO.1),
    };
    let loaded = job
        .path
        .as_deref()
        .and_then(|path| match load_cached(path, mode) {
            Ok(img) => Some(img),
            Err(e) => {
                eprintln!("niriplay: artwork {}: {e:#}", path.display());
                None
            }
        });
    match (kind, loaded) {
        (Kind::Cover, Some(img)) => Art {
            kind,
            index,
            accent: dominant(&img),
            image: Some(img),
        },
        (Kind::Cover, None) => Art {
            kind,
            index,
            accent: None,
            image: Some(generated(index as u32, job.accent)),
        },
        (_, image) => Art {
            kind,
            index,
            image,
            accent: None,
        },
    }
}

#[derive(Clone, Copy, Hash)]
enum Mode {
    /// A square tile: near-square art is center-cropped, while tall or wide art is
    /// shown whole over a blurred, darkened copy of itself so titles aren't cut off.
    Square(u32),
    /// Scale and center-crop to exactly this size.
    Fill(u32, u32),
    /// Scale down to fit inside this size, keeping the aspect ratio.
    Fit(u32, u32),
}

fn decode(path: &Path) -> Result<image::DynamicImage> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(768 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

fn load_cached(path: &Path, mode: Mode) -> Result<RgbaImage> {
    let cached = cache_file(path, mode);
    if let Some(file) = &cached
        && let Ok(img) = image::open(file)
    {
        // Touch it so frequently used thumbnails survive pruning.
        let _ = fs::File::options()
            .write(true)
            .open(file)
            .and_then(|f| f.set_modified(SystemTime::now()));
        return Ok(img.to_rgba8());
    }
    let source = decode(path)?;
    let img = match mode {
        Mode::Square(side) => square(&source, side),
        Mode::Fill(w, h) => source.resize_to_fill(w, h, FilterType::Triangle),
        Mode::Fit(w, h) if source.width() > w || source.height() > h => {
            source.resize(w, h, FilterType::Triangle)
        }
        Mode::Fit(..) => source,
    }
    .to_rgba8();
    if let Some(file) = cached {
        let _ = store(&file, &img);
    }
    Ok(img)
}

fn square(source: &image::DynamicImage, side: u32) -> image::DynamicImage {
    let ratio = source.width() as f32 / source.height() as f32;
    let filled = source.resize_to_fill(side, side, FilterType::Triangle);
    if (0.85..=1.18).contains(&ratio) {
        return filled;
    }
    let mut backdrop = imageops::blur(&filled.to_rgba8(), side as f32 / 28.);
    for p in backdrop.pixels_mut() {
        for c in &mut p.0[..3] {
            *c = (f32::from(*c) * 0.5) as u8;
        }
    }
    let whole = source.resize(side, side, FilterType::Triangle).to_rgba8();
    let (x, y) = ((side - whole.width()) / 2, (side - whole.height()) / 2);
    imageops::overlay(&mut backdrop, &whole, i64::from(x), i64::from(y));
    image::DynamicImage::ImageRgba8(backdrop)
}

fn cache_dir() -> Option<PathBuf> {
    let base = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| Path::new(&h).join(".cache")))?;
    Some(base.join("niriplay/thumbs"))
}

/// Thumbnail location, keyed by the source's path, size and modification time.
fn cache_file(path: &Path, mode: Mode) -> Option<PathBuf> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    let mut hasher = DefaultHasher::new();
    (CACHE_VERSION, path, meta.len(), modified.as_nanos(), mode).hash(&mut hasher);
    Some(cache_dir()?.join(format!("{:016x}.png", hasher.finish())))
}

fn store(file: &Path, img: &RgbaImage) -> Result<()> {
    let dir = file.parent().expect("cache files have a parent");
    fs::create_dir_all(dir)?;
    let temp = file.with_extension(format!("tmp{}", std::process::id()));
    let result = (|| -> Result<()> {
        let out = BufWriter::new(fs::File::create(&temp)?);
        let encoder = PngEncoder::new_with_quality(out, CompressionType::Fast, PngFilter::Sub);
        img.write_with_encoder(encoder)?;
        fs::rename(&temp, file)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn prune_cache() {
    let Some(entries) = cache_dir().and_then(|dir| fs::read_dir(dir).ok()) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > CACHE_MAX_AGE);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The most vivid hue in an image, brightened so dark text stays readable on it.
fn dominant(img: &RgbaImage) -> Option<Rgb> {
    const BINS: usize = 24;
    let mut weight = [0f32; BINS];
    let mut sum = [[0f32; 3]; BINS];
    let mut samples = 0f32;
    for p in img.pixels().step_by(5) {
        samples += 1.;
        if p[3] < 200 {
            continue;
        }
        let [r, g, b] = [p[0], p[1], p[2]].map(|c| f32::from(c) / 255.);
        let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
        let chroma = hi - lo;
        let saturation = if hi > 0. { chroma / hi } else { 0. };
        if saturation < 0.3 || hi < 0.25 {
            continue;
        }
        let hue = if hi == r {
            ((g - b) / chroma).rem_euclid(6.)
        } else if hi == g {
            (b - r) / chroma + 2.
        } else {
            (r - g) / chroma + 4.
        };
        let bin = ((hue / 6.) * BINS as f32) as usize % BINS;
        let w = saturation * hi;
        weight[bin] += w;
        for (acc, c) in sum[bin].iter_mut().zip([r, g, b]) {
            *acc += c * w;
        }
    }
    let (best, total) = weight
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, w)| (i, *w))?;
    if total < samples * 0.02 {
        return None;
    }
    let mean = sum[best].map(|c| c / total);
    let peak = mean.iter().copied().fold(0., f32::max).max(0.01);
    let [r, g, b] = mean.map(|c| (c * (0.93 / peak).min(3.)).clamp(0., 1.) * 255.);
    Some(Rgb(r as u8, g as u8, b as u8))
}

/// Loads a wallpaper, cropped to fill 16:10 and optionally blurred.
///
/// Blurring happens on a half-size copy, which is both much faster and
/// indistinguishable once the result is scaled back up.
pub fn backdrop(path: &Path, blur: f32) -> Result<RgbaImage> {
    let image = decode(path)?;
    if blur <= 0. {
        return Ok(image
            .resize_to_fill(BACKDROP_W, BACKDROP_H, FilterType::Triangle)
            .to_rgba8());
    }
    let small = image.resize_to_fill(BACKDROP_W / 2, BACKDROP_H / 2, FilterType::Triangle);
    Ok(imageops::blur(&small.to_rgba8(), blur / 2.))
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

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn dominant_colour_ignores_grey_and_is_brightened() {
        let grey = RgbaImage::from_pixel(32, 32, Rgba([120, 120, 120, 255]));
        assert!(dominant(&grey).is_none());
        let mut img = RgbaImage::from_pixel(64, 64, Rgba([90, 90, 90, 255]));
        for (x, _, p) in img.enumerate_pixels_mut() {
            if x < 40 {
                *p = Rgba([100, 20, 20, 255]);
            }
        }
        let Rgb(r, g, b) = dominant(&img).unwrap();
        assert!(r > 200 && g < 80 && b < 80, "got {r},{g},{b}");
    }

    #[test]
    fn thumbnails_are_cached_and_follow_the_source() {
        let dir = env::temp_dir().join(format!("niriplay-thumbs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("cover.png");
        RgbaImage::from_pixel(100, 60, Rgba([200, 30, 30, 255]))
            .save(&source)
            .unwrap();
        let file = dir.join("thumb.png");
        let first = decode(&source)
            .unwrap()
            .resize_to_fill(20, 20, FilterType::Triangle)
            .to_rgba8();
        store(&file, &first).unwrap();
        assert_eq!(image::open(&file).unwrap().to_rgba8(), first);
        let key = |mode| cache_file(&source, mode);
        assert_eq!(key(Mode::Fill(20, 20)), key(Mode::Fill(20, 20)));
        assert_ne!(key(Mode::Fill(20, 20)), key(Mode::Fill(30, 30)));
        fs::remove_dir_all(&dir).unwrap();
    }
}
