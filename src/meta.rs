//! Background lookup of a game folder's size and modification time.

use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

const MAX_ENTRIES: usize = 250_000;
const MAX_TIME: Duration = Duration::from_secs(4);

pub struct Request {
    pub index: usize,
    pub dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Meta {
    pub bytes: u64,
    /// False when the scan stopped early, so `bytes` is a lower bound.
    pub complete: bool,
    pub modified: Option<SystemTime>,
}

/// Answers are `None` for requests dropped because a newer one arrived.
pub fn worker() -> (Sender<Request>, Receiver<(usize, Option<Meta>)>) {
    let (send, jobs) = mpsc::channel::<Request>();
    let (done, results) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(mut job) = jobs.recv() {
            while let Ok(newer) = jobs.try_recv() {
                if done.send((job.index, None)).is_err() {
                    return;
                }
                job = newer;
            }
            if done.send((job.index, scan(&job.dir))).is_err() {
                return;
            }
        }
    });
    (send, results)
}

fn scan(dir: &std::path::Path) -> Option<Meta> {
    let root = fs::metadata(dir).ok().filter(|m| m.is_dir())?;
    let started = Instant::now();
    let mut bytes = 0;
    let mut seen = 0;
    let mut stack = vec![dir.to_owned()];
    let mut complete = true;
    'walk: while let Some(folder) = stack.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES || started.elapsed() > MAX_TIME {
                complete = false;
                break 'walk;
            }
            let Ok(info) = entry.metadata() else {
                continue;
            };
            let kind = info.file_type();
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                bytes += info.len();
            }
        }
    }
    Some(Meta {
        bytes,
        complete,
        modified: root.modified().ok(),
    })
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000. && unit < UNITS.len() - 1 {
        value /= 1000.;
        unit += 1;
    }
    match unit {
        0 => format!("{bytes} B"),
        1 | 2 => format!("{value:.0} {}", UNITS[unit]),
        _ => format!("{value:.1} {}", UNITS[unit]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_use_decimal_units() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_500_000), "2 MB");
        assert_eq!(size(12_340_000_000), "12.3 GB");
    }

    #[test]
    fn scan_counts_nested_files() {
        let dir = std::env::temp_dir().join(format!("niriplay-meta-{}", std::process::id()));
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("one"), [0; 10]).unwrap();
        fs::write(dir.join("a/b/two"), [0; 32]).unwrap();
        let meta = scan(&dir).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(meta.bytes, 42);
        assert!(meta.complete);
        assert!(scan(&dir).is_none());
    }
}
