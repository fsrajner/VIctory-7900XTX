//! Diagnostics: how far the CPU's fills of upload memory could be foreseen
//! (`VICTORY_PREDICT_STATS=1`; off by default).
//!
//! Why: about 7,500 constant buffers a frame are read out of title memory
//! on the CPU when a submission is prepared (`Step::Fill`), and a few of
//! them wait for the card first (16 ms a frame at the opening, the
//! submitting thread standing). Before anything is made to prepare them
//! ahead, or to have the card read them where the title wrote them, this
//! says what that would meet:
//!
//! - the same place and size as a frame before: how often a fill comes back
//!   (a guess by place would be right);
//! - with the same bytes as the time before: a copy made ahead would have
//!   been right without the title writing anything new;
//! - in memory the card can read where the title wrote it (the card's heaps
//!   under the title, `VICTORY_LINUX_GTT_HOME` and `_POOL`): the card could
//!   read it at the time it runs, as on the console, with no copy at all;
//! - on 256 bytes: what a constant buffer view needs to point there.
//!
//! Each fill's bytes are hashed, so this costs a little (on the order of a
//! millisecond a frame on all threads); for measuring only.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PREDICT_STATS").is_some_and(|v| v == "1"))
}

/// Place and size of a fill: its bytes' hash, the frame it was last seen,
/// whether it waited for the card the last time.
static SEEN: Mutex<Option<HashMap<(usize, usize), (u64, u64)>>> = Mutex::new(None);

/// Since the last line: fills, their bytes; seen the frame before, seen
/// earlier this same frame, seen within 8 frames; of the ones seen before,
/// the same bytes, their bytes; in the card's heaps at home, in the pool;
/// on 256 bytes; on 256 bytes and in the card's heaps.
static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// Since the last line: fills seen before at the same place and size, by
/// how many frames ago: 1, 2, 3, 4 to 8, 9 to 63. A ring a frame's slot of
/// which comes back after the same count each time (frames in flight) shows
/// one sharp column; a ring that rolls on as far as its fence allows, a
/// spread.
static AGO: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn hash(bytes: &[u8]) -> u64 {
    // FNV-1a by 8 bytes: enough to tell bytes that changed.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut words = bytes.chunks_exact(8);
    for w in &mut words {
        h = (h ^ u64::from_le_bytes(w.try_into().unwrap_or_default()))
            .wrapping_mul(0x0100_0000_01b3);
    }
    for &b in words.remainder() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A fill of `len` bytes at `src` was done on the CPU.
pub(crate) fn fill(src: usize, len: usize) {
    if !on() || len == 0 {
        return;
    }
    thread_local! {
        static BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let h = BUF.with(|b| {
        let mut b = b.borrow_mut();
        b.clear();
        b.resize(len, 0);
        crate::host::read_into(src as *const u8, &mut b).then(|| hash(&b))
    });
    let Some(h) = h else { return };
    let frame = crate::queue::presented();
    let add = |i: usize, n: u64| {
        COUNTS[i].fetch_add(n, Ordering::Relaxed);
    };
    add(0, 1);
    add(1, len as u64);
    let before = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        seen.get_or_insert_with(Default::default)
            .insert((src, len), (h, frame))
    };
    if let Some((was, at)) = before {
        if at + 1 == frame {
            add(2, 1);
        } else if at == frame {
            add(3, 1);
        }
        if frame - at <= 8 {
            add(4, 1);
        }
        let ago = match frame - at {
            0 => None,
            1 => Some(0),
            2 => Some(1),
            3 => Some(2),
            4..=8 => Some(3),
            _ => Some(4),
        };
        if let Some(i) = ago {
            AGO[i].fetch_add(1, Ordering::Relaxed);
        }
        if was == h {
            add(5, 1);
            add(6, len as u64);
        }
    }
    let card = crate::inplace::card_reads(src, len);
    match card {
        "home" => add(7, 1),
        "pool" | "gtt" => add(8, 1),
        _ => {}
    }
    if src % 256 == 0 {
        add(9, 1);
        if card != "-" {
            add(10, 1);
        }
    }
}

/// For the frame-rate line.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let c: Vec<f64> = COUNTS
        .iter()
        .map(|c| c.swap(0, Ordering::Relaxed) as f64)
        .collect();
    let n = c[0].max(1.0);
    let pct = |v: f64| 100.0 * v / n;
    let ago: Vec<f64> = AGO
        .iter()
        .map(|c| c.swap(0, Ordering::Relaxed) as f64)
        .collect();
    let all = ago.iter().sum::<f64>().max(1.0);
    let ago: Vec<f64> = ago.iter().map(|v| 100.0 * v / all).collect();
    tracing::info!(
        "fills foreseen (VICTORY_PREDICT_STATS), per frame: {:.0} fills of {:.0} KB on the CPU; the same place and size {:.0}% the frame \
         before, {:.0}% earlier this frame, {:.0}% within 8 frames; {:.0}% with the same bytes as the time before ({:.0} KB); the card \
         could read them where the title wrote them: {:.0}% at home, {:.0}% in the pool or another heap of the card's; on 256 bytes {:.0}%, of all {:.0}% on 256 bytes \
         and there; seen before by frames ago: 1: {:.0}%, 2: {:.0}%, 3: {:.0}%, 4-8: {:.0}%, 9-63: {:.0}%",
        c[0] / frames,
        c[1] / frames / 1024.0,
        pct(c[2]),
        pct(c[3]),
        pct(c[4]),
        pct(c[5]),
        c[6] / frames / 1024.0,
        pct(c[7]),
        pct(c[8]),
        pct(c[9]),
        pct(c[10]),
        ago[0],
        ago[1],
        ago[2],
        ago[3],
        ago[4],
    );
    // What was not seen for 64 frames goes.
    let now = crate::queue::presented();
    if let Some(seen) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        seen.retain(|_, (_, at)| now.saturating_sub(*at) < 64);
    }
}
