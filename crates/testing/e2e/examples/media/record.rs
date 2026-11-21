//! The frames of an animation: `grim` grabs the crop at a fixed rate while the steps run, each frame
//! with the moment it was taken and the pointer drawn on it. Worker threads compress the frames to
//! PNG files as they come, so that a long recording stays small; ffmpeg assembles them with their
//! real durations.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use atria_e2e::Bounds;

/// What a capture asks of its recording.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Encoding {
    /// Frames a second.
    pub(crate) fps: u32,
    /// The largest the GIF may be, in bytes.
    pub(crate) budget: u64,
    /// Whether an MP4 of the same frames is written next to the GIF.
    pub(crate) mp4: bool,
}

/// Where the pointer is, shared with the grabber: packed `x << 32 | y`, or `NONE`. A hidden pointer
/// stays out of the frames until it moves.
#[derive(Debug, Default)]
pub(crate) struct PointerAt {
    at: AtomicI64,
    hidden_at: AtomicI64,
}

const NONE: i64 = i64::MIN;

impl PointerAt {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            at: AtomicI64::new(NONE),
            hidden_at: AtomicI64::new(NONE),
        })
    }

    pub(crate) fn set(&self, at: Option<(i32, i32)>) {
        let packed = at.map_or(NONE, |(x, y)| {
            (i64::from(x) << 32) | i64::from(y.cast_unsigned())
        });
        self.at.store(packed, Ordering::Relaxed);
    }

    /// Keeps the pointer out of the frames, where it is now, until it moves.
    pub(crate) fn hide(&self) {
        self.hidden_at
            .store(self.at.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    fn get(&self) -> Option<(i32, i32)> {
        let packed = self.at.load(Ordering::Relaxed);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the two halves packed by set"
        )]
        (packed != NONE && packed != self.hidden_at.load(Ordering::Relaxed))
            .then_some(((packed >> 32) as i32, packed as i32))
    }
}

/// Frames compressed at once; a grab takes about as long as two compressions.
const WORKERS: usize = 3;

/// One grabbed frame.
#[derive(Debug)]
struct Frame {
    path: PathBuf,
    at: Instant,
}

/// A grabber running in its own thread until [`stop`](Recorder::stop).
#[derive(Debug)]
pub(crate) struct Recorder {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<Grabbed, String>>,
    dir: PathBuf,
    scale: u32,
    encoding: Encoding,
}

/// What the grabber made: the frames and the size of the first one in pixels.
#[derive(Debug)]
struct Grabbed {
    frames: Vec<Frame>,
    size: (u32, u32),
}

#[expect(
    clippy::disallowed_methods,
    reason = "the grabber keeps a fixed rate with the clock, which no event paces"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

/// Runs `grim` for a region of the layout: the frame as a binary PPM.
fn grab(region: Bounds, scale: u32) -> Result<Vec<u8>, String> {
    let done = Command::new("grim")
        .args(["-t", "ppm", "-g"])
        .arg(format!(
            "{},{} {}x{}",
            region.0, region.1, region.2, region.3
        ))
        .args(["-s", &scale.to_string(), "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("running grim: {error}"))?;
    if done.status.success() {
        Ok(done.stdout)
    } else {
        Err(format!(
            "grim failed: {}: {}",
            done.status,
            String::from_utf8_lossy(&done.stderr).trim()
        ))
    }
}

/// Compresses the PPM `data` to the PNG file `path`.
fn compress(data: &[u8], path: &Path) -> Result<(), String> {
    let (width, height, offset) = ppm_header(data)?;
    let pixels = data.get(offset..).ok_or("a truncated PPM")?;
    let file = fs::File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder
        .write_header()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    writer
        .write_image_data(pixels)
        .and_then(|()| writer.finish())
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// A worker: compresses what the grabber sends until it hangs up.
fn work(jobs: &Mutex<Receiver<(PathBuf, Vec<u8>)>>) -> Result<(), String> {
    loop {
        let job = jobs
            .lock()
            .map_err(|_error| "a worker panicked".to_owned())?
            .recv();
        let Ok((path, data)) = job else {
            return Ok(());
        };
        compress(&data, &path)?;
    }
}

/// Grabs at the rate until `stop`, handing each frame to the workers.
fn grabbing(
    stop: &AtomicBool,
    dir: &Path,
    region: Bounds,
    scale: u32,
    pointer: &PointerAt,
    fps: u32,
    jobs: &SyncSender<(PathBuf, Vec<u8>)>,
) -> Result<Grabbed, String> {
    let period = Duration::from_micros(1_000_000 / u64::from(fps));
    let mut frames = Vec::new();
    let mut size = (0, 0);
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let path = dir.join(format!("{:05}.png", frames.len()));
        let mut data = grab(region, scale)?;
        let at = Instant::now();
        let (width, height, offset) = ppm_header(&data)?;
        if frames.is_empty() {
            size = (width, height);
        }
        if let Some(at_pointer) = pointer.get() {
            draw_pointer(
                &mut data,
                (width, height, offset),
                region,
                scale,
                at_pointer,
            );
        }
        // a full queue holds the grabber back: the workers decide the rate they can keep
        jobs.send((path.clone(), data))
            .map_err(|_error| "the workers stopped".to_owned())?;
        frames.push(Frame { path, at });
        next += period;
        // a grab slower than the rate skips the slots it missed
        let now = Instant::now();
        if next > now {
            pause(next - now);
        } else {
            next = now;
        }
    }
    Ok(Grabbed { frames, size })
}

impl Recorder {
    /// Starts grabbing `region` at `scale` into files of `dir`.
    pub(crate) fn start(
        dir: &Path,
        region: Bounds,
        scale: u32,
        pointer: Arc<PointerAt>,
        encoding: Encoding,
    ) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (stop, dir) = (Arc::clone(&stop), dir.to_owned());
            std::thread::spawn(move || {
                let (jobs, queue) = sync_channel(WORKERS);
                let queue = Mutex::new(queue);
                std::thread::scope(|scope| {
                    let workers: Vec<_> =
                        (0..WORKERS).map(|_| scope.spawn(|| work(&queue))).collect();
                    let grabbed =
                        grabbing(&stop, &dir, region, scale, &pointer, encoding.fps, &jobs);
                    drop(jobs);
                    for worker in workers {
                        worker
                            .join()
                            .map_err(|_error| "a worker panicked".to_owned())??;
                    }
                    grabbed
                })
            })
        };
        Ok(Self {
            stop,
            thread,
            dir: dir.to_owned(),
            scale,
            encoding,
        })
    }

    /// Ends the grabbing and throws the frames away, for a capture that failed.
    pub(crate) fn abort(self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.thread.join());
        drop(fs::remove_dir_all(&self.dir));
    }

    /// Ends the grabbing and assembles `out`: the frames' size in pixels, their count and the
    /// file's size in bytes.
    pub(crate) fn stop(self, out: &Path) -> Result<Assembled, String> {
        self.stop.store(true, Ordering::Relaxed);
        let Self {
            thread,
            dir,
            scale,
            encoding,
            ..
        } = self;
        let grabbed = thread
            .join()
            .map_err(|_error| "the grabber panicked".to_owned())
            .and_then(|done| done);
        let made = grabbed.and_then(|grabbed| assemble(&grabbed, &dir, scale, encoding, out));
        drop(fs::remove_dir_all(&dir));
        made
    }
}

/// Encodes the frames into `out` and checks its size.
fn assemble(
    grabbed: &Grabbed,
    dir: &Path,
    scale: u32,
    encoding: Encoding,
    out: &Path,
) -> Result<Assembled, String> {
    {
        let Grabbed { frames, size } = grabbed;
        if frames.is_empty() {
            return Err("no frame was grabbed".to_owned());
        }
        let (width, height) = *size;
        let Encoding { fps, budget, mp4 } = encoding;
        let period = 1.0 / f64::from(fps);
        let gaps: Vec<f64> = frames
            .iter()
            .zip(frames.iter().skip(1))
            .map(|(frame, next)| next.at.duration_since(frame.at).as_secs_f64() * 1000.0)
            .collect();
        let interval_ms = (
            gaps.iter().sum::<f64>() / f64::from(u32::try_from(gaps.len().max(1)).unwrap_or(1)),
            gaps.iter().copied().fold(0.0, f64::max),
        );
        let list = dir.join("frames.ffconcat");
        let mut text = String::from("ffconcat version 1.0\n");
        for (frame, next) in frames.iter().zip(frames.iter().skip(1)) {
            let seconds = next.at.duration_since(frame.at).as_secs_f64();
            writeln!(
                text,
                "file '{}'\nduration {seconds:.4}",
                frame.path.display()
            )
            .map_err(|error| error.to_string())?;
        }
        // the last frame lasts one period, and the demuxer needs it named once more
        if let Some(last) = frames.last() {
            writeln!(
                text,
                "file '{p}'\nduration {period:.4}\nfile '{p}'",
                p = last.path.display()
            )
            .map_err(|error| error.to_string())?;
        }
        fs::write(&list, text).map_err(|error| format!("{}: {error}", list.display()))?;
        let filter = format!(
            "fps={fps},split[a][b];[a]palettegen=stats_mode=diff[p];\
             [b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
        );
        encode(&list, &["-vf", &filter, "-loop", "0"], out)?;
        if mp4 {
            // H.264 in yuv420p needs even sides
            let filter = format!("fps={fps},scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p");
            let args = [
                "-vf",
                &filter,
                "-c:v",
                "libx264",
                "-crf",
                "18",
                "-movflags",
                "+faststart",
            ];
            encode(&list, &args, &out.with_extension("mp4"))?;
        }
        let bytes = fs::metadata(out)
            .map_err(|error| format!("{}: {error}", out.display()))?
            .len();
        if bytes > budget {
            drop(fs::remove_file(out));
            drop(fs::remove_file(out.with_extension("mp4")));
            return Err(format!(
                "{bytes} bytes over the {budget} budget with {} frames of {width}x{height} at scale {}: shorten it or crop tighter",
                frames.len(),
                scale
            ));
        }
        Ok(Assembled {
            width,
            height,
            frames: frames.len(),
            bytes,
            interval_ms,
        })
    }
}

/// Runs ffmpeg over the frame list into `out`.
fn encode(list: &Path, args: &[&str], out: &Path) -> Result<(), String> {
    let done = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(list)
        .args(args)
        .arg(out)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("running ffmpeg: {error}"))?;
    if done.status.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg: {}", String::from_utf8_lossy(&done.stderr)))
    }
}

/// What assembling made.
#[derive(Debug)]
pub(crate) struct Assembled {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) frames: usize,
    pub(crate) bytes: u64,
    /// The mean and the longest time between two grabbed frames, in milliseconds.
    pub(crate) interval_ms: (f64, f64),
}

/// `(width, height, offset of the pixels)` of a binary PPM.
fn ppm_header(data: &[u8]) -> Result<(u32, u32, usize), String> {
    let bad = || "not a binary PPM".to_owned();
    let mut fields = Vec::new();
    let mut at = 0;
    while fields.len() < 4 {
        while data.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        let start = at;
        while data.get(at).is_some_and(|byte| !byte.is_ascii_whitespace()) {
            at += 1;
        }
        let word = data
            .get(start..at)
            .filter(|word| !word.is_empty())
            .ok_or_else(bad)?;
        fields.push(String::from_utf8_lossy(word).into_owned());
    }
    // one blank follows the last field
    at += 1;
    let number = |text: &String| text.parse::<u32>().map_err(|_error| bad());
    match fields.as_slice() {
        [magic, width, height, _] if magic == "P6" => Ok((number(width)?, number(height)?, at)),
        _ => Err(bad()),
    }
}

/// The arrow of a pointer: `X` outline, `.` fill, tip at the top left.
const ARROW: [&str; 19] = [
    "X",
    "XX",
    "X.X",
    "X..X",
    "X...X",
    "X....X",
    "X.....X",
    "X......X",
    "X.......X",
    "X........X",
    "X.....XXXXX",
    "X..X..X",
    "X.X X..X",
    "XX  X..X",
    "X    X..X",
    "     X..X",
    "      X..X",
    "      X..X",
    "       XX",
];

/// Draws the pointer onto the PPM `data` of `region`, where the layout point `at` is.
fn draw_pointer(
    data: &mut [u8],
    (width, height, offset): (u32, u32, usize),
    region: Bounds,
    scale: u32,
    at: (i32, i32),
) {
    let step = i64::from(scale);
    let origin = (
        i64::from(at.0 - region.0) * step,
        i64::from(at.1 - region.1) * step,
    );
    let (width, height) = (i64::from(width), i64::from(height));
    for (row, line) in ARROW.iter().enumerate() {
        for (column, mark) in line.bytes().enumerate() {
            let colour: u8 = match mark {
                b'X' => 0,
                b'.' => 255,
                _ => continue,
            };
            let (row, column) = (
                i64::try_from(row).unwrap_or(0),
                i64::try_from(column).unwrap_or(0),
            );
            for dy in 0..step {
                for dx in 0..step {
                    let (x, y) = (origin.0 + column * step + dx, origin.1 + row * step + dy);
                    if (0..width).contains(&x) && (0..height).contains(&y) {
                        let index = offset + usize::try_from((y * width + x) * 3).unwrap_or(0);
                        if let Some(pixel) = data.get_mut(index..index + 3) {
                            pixel.fill(colour);
                        }
                    }
                }
            }
        }
    }
}
