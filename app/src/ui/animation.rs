//! Animated pictures in the window (an animated WebP cover or page art), each frame decoded as it
//! comes due, never all at once (`gm_core::picture::Frames`).
//!
//! - **From its file**: an animation keeps only its file open (`Frames::open`), not its bytes,
//!   so the covers near the screen hold no more than their first frames until they play.
//! - **Bounded worker pool**: a shared pool of 2–4 worker threads (`Pool`) decodes the next frame
//!   of each playing animation on demand while the current frame shows (`image::decode_frame`), so
//!   even `AnimatedCovers::Always` never spawns an unbounded number of OS threads. Dropping an
//!   `Animation` discards any queued weak reference automatically.
//! - **The renderer** asks for the frame to draw (`Animation::frame`) and hears when the next one
//!   is due. Frames never go through the app's `update`, so playing rebuilds no view; the shell
//!   draws again when the next frame is due (`render::Drawn::next_frame`). A frame the pool hasn't
//!   finished is looked for again a moment later (`LATE`), the current one still showing.
//! - **Stopping** (the pointer leaves a tile that plays on hover, the window goes behind another)
//!   shows the still picture again, and the next play starts from the first frame.
//! - **One clock for all**: each animation keeps its own frames' times, but says its next frame is
//!   due at the next tick of a shared 60 Hz clock (`on_tick`), so any number playing together have
//!   the window drawn at most 60 times a second.
//! - **How many play** is the views' choice (`el::Play`); with `Play::Limited` (Settings ▸
//!   Appearance ▸ Animated covers ▸ Automatic) at most `automatic_limit` in a frame.

use std::collections::VecDeque;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use gm_core::picture::Frames;

use super::image::{self, Picture};

/// How soon to look again for a frame the pool hasn't finished.
const LATE: Duration = Duration::from_millis(8);
/// The shared clock's tick: 60 a second.
const TICK: Duration = Duration::from_nanos(16_666_667);
/// The most `Play::Limited` animations a frame plays.
const LIMITED_MOST: usize = 6;
/// Bounds on the shared animation decode worker pool.
const POOL_MIN: usize = 2;
const POOL_MAX: usize = 4;

/// How many `Play::Limited` animations play at once: half the processor's threads, from 1 to
/// `LIMITED_MOST`.
pub fn automatic_limit() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |threads| threads.get() / 2)
        .clamp(1, LIMITED_MOST)
}

/// How many shared worker threads decode animation frames across the whole window.
fn pool_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(POOL_MIN, |threads| threads.get() / 4)
        .clamp(POOL_MIN, POOL_MAX)
}

/// Shared bounded worker pool serving every active `Animation`.
struct Pool {
    queue: Mutex<VecDeque<Weak<Shared>>>,
    wake: Condvar,
}

impl Pool {
    fn start_workers() -> &'static Arc<Pool> {
        static POOL: OnceLock<Arc<Pool>> = OnceLock::new();
        POOL.get_or_init(|| {
            let pool = Arc::new(Pool {
                queue: Mutex::new(VecDeque::new()),
                wake: Condvar::new(),
            });
            for index in 0..pool_threads() {
                let worker_pool = Arc::clone(&pool);
                let _ = std::thread::Builder::new()
                    .name(format!("animation-{index}"))
                    .spawn(move || worker_loop(&worker_pool));
            }
            pool
        })
    }

    fn enqueue(job: Weak<Shared>) {
        let pool = Self::start_workers();
        if let Ok(mut queue) = pool.queue.lock() {
            queue.push_back(job);
            pool.wake.notify_one();
        }
    }
}

/// The first tick of the shared clock at or after `at`.
fn on_tick(at: Instant) -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    let start = *START.get_or_init(Instant::now);
    let tick = TICK.as_nanos();
    let ticks = at
        .saturating_duration_since(start)
        .as_nanos()
        .div_ceil(tick);
    start + Duration::from_nanos(u64::try_from(ticks * tick).unwrap_or(u64::MAX))
}

/// An animated picture, playing or not.
pub struct Animation {
    shared: Arc<Shared>,
    clock: Mutex<Clock>,
}

/// What the renderer and the shared worker pool share for one animation.
struct Shared {
    slot: Mutex<Slot>,
    /// The file decoder, accessed by at most one pool worker at a time (`Slot::queued`).
    frames: Mutex<Frames<BufReader<File>>>,
    /// The size its frames are made to cover, in pixels.
    size: (u32, u32),
}

#[derive(Default)]
struct Slot {
    /// The next frame, decoded ahead, and how long it shows.
    ready: Option<(Arc<Picture>, Duration)>,
    /// Frames are wanted.
    playing: bool,
    /// Start again from the first frame.
    rewind: bool,
    /// No more frames: all were played, or one couldn't be read.
    done: bool,
    /// The `Animation` is gone.
    stop: bool,
    /// This animation is currently queued or being decoded by a pool worker.
    queued: bool,
}

/// The renderer's side: what shows, until when.
#[derive(Default)]
struct Clock {
    shown: Option<Arc<Picture>>,
    due: Option<Instant>,
    playing: bool,
}

impl Animation {
    /// The animated picture in `file`, its frames made to cover `size` pixels and read from the
    /// file as it plays; `None` when it is no animated picture. Blocking: the file is opened and
    /// its chunks listed.
    pub fn open(file: &Path, size: (u32, u32)) -> Option<Arc<Self>> {
        let frames = Frames::open(file)?;
        Some(Arc::new(Self {
            shared: Arc::new(Shared {
                slot: Mutex::default(),
                frames: Mutex::new(frames),
                size,
            }),
            clock: Mutex::default(),
        }))
    }

    /// What to draw at `now`: the frame showing (`None`: the still picture), and how long until
    /// the next one is due (`None`: nothing more changes). `play`: whether it plays now.
    pub fn frame(&self, now: Instant, play: bool) -> (Option<Arc<Picture>>, Option<Duration>) {
        let (Ok(mut clock), Ok(mut slot)) = (self.clock.lock(), self.shared.slot.lock()) else {
            return (None, None);
        };
        if !play {
            if clock.playing {
                *clock = Clock::default();
                slot.ready = None;
                slot.playing = false;
                slot.rewind = true;
                slot.done = false;
            }
            return (None, None);
        }
        if !clock.playing {
            clock.playing = true;
            slot.playing = true;
            enqueue_if_needed(&self.shared, &mut slot);
        }
        let due = clock.due.unwrap_or(now);
        if now >= due {
            match slot.ready.take() {
                Some((picture, shows)) => {
                    clock.shown = Some(picture);
                    // Late (a slow decode, the window was busy): the next counts from now.
                    let next = due + shows;
                    clock.due = Some(if next < now { now + shows } else { next });
                    enqueue_if_needed(&self.shared, &mut slot);
                }
                None if slot.done => return (clock.shown.clone(), None),
                None => {
                    enqueue_if_needed(&self.shared, &mut slot);
                    return (clock.shown.clone(), Some(LATE));
                }
            }
        }
        // Said on the shared clock; the frame itself is taken at its own time, which comes first.
        let next = clock
            .due
            .map(|due| on_tick(due).saturating_duration_since(now));
        (clock.shown.clone(), next)
    }
}

impl Drop for Animation {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.shared.slot.lock() {
            slot.stop = true;
            slot.playing = false;
            slot.ready = None;
        }
    }
}

/// Queues `shared` on the shared worker pool when it needs a frame decoded and isn't already
/// queued.
fn enqueue_if_needed(shared: &Arc<Shared>, slot: &mut Slot) {
    if !slot.stop && slot.playing && !slot.done && slot.ready.is_none() && !slot.queued {
        slot.queued = true;
        Pool::enqueue(Arc::downgrade(shared));
    }
}

/// Worker loop shared by all active animations: pops the next animation needing a frame, decodes
/// one frame, and returns immediately to serve the next animation in the queue.
fn worker_loop(pool: &Pool) {
    loop {
        let weak = {
            let Ok(mut queue) = pool.queue.lock() else {
                return;
            };
            loop {
                if let Some(job) = queue.pop_front() {
                    break job;
                }
                queue = match pool.wake.wait(queue) {
                    Ok(queue) => queue,
                    Err(_) => return,
                };
            }
        };
        let Some(shared) = weak.upgrade() else {
            continue;
        };
        let rewind = {
            let Ok(mut slot) = shared.slot.lock() else {
                continue;
            };
            if slot.stop || !slot.playing || slot.done || slot.ready.is_some() {
                slot.queued = false;
                continue;
            }
            std::mem::take(&mut slot.rewind)
        };
        let frame = shared.frames.lock().ok().and_then(|mut frames| {
            if rewind {
                frames.rewind();
            }
            frames
                .next_frame()
                .ok()
                .flatten()
                .and_then(|(frame, shows)| {
                    let picture = image::decode_frame(frame, shared.size)?;
                    Some((Arc::new(picture), shows))
                })
        });
        let Ok(mut slot) = shared.slot.lock() else {
            continue;
        };
        slot.queued = false;
        if slot.stop {
            continue;
        }
        // Stopped or rewound while decoding: discard this stale frame and re-queue if playing.
        if slot.rewind || !slot.playing {
            enqueue_if_needed(&shared, &mut slot);
            continue;
        }
        match frame {
            Some(frame) => slot.ready = Some(frame),
            None => slot.done = true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_said_due_on_one_clock_and_automatic_plays_a_few() {
        // Any two times within one tick are said due at the same tick, never before their own.
        let now = Instant::now();
        let (a, b) = (
            on_tick(now + Duration::from_millis(3)),
            on_tick(now + Duration::from_millis(9)),
        );
        assert!(a >= now + Duration::from_millis(3));
        assert!(b >= now + Duration::from_millis(9));
        assert!(a == b || b.duration_since(a) == TICK);
        // A time on a tick stays.
        assert_eq!(on_tick(a), a);
        assert!(on_tick(a + Duration::from_nanos(1)).duration_since(a) == TICK);
        // At least one, at most `LIMITED_MOST`; worker pool stays bounded to 2..=4 threads.
        assert!((1..=LIMITED_MOST).contains(&automatic_limit()));
        assert!((POOL_MIN..=POOL_MAX).contains(&pool_threads()));
    }
}
