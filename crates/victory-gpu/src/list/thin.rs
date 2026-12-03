//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;
/// Keep room for the old pool's usual 1,024 chunks, with a byte ceiling
/// for buffers that grew while they were recording.
const MAX_SPARE_CHUNKS: usize = 1024;
const MAX_SPARE_WORDS: usize = (16 * 1024 * 1024) / size_of::<u64>();

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// How a list that binds a pipeline of the title's decoration bake is
/// translated (`VICTORY_THIN_BAKE`; 2 when unset): 0, by our threads like
/// any other, as before; 1, at the title's calls from that bind on, until it
/// binds another pipeline, once what was written of the list before is
/// translated; 2, as 1, and once all that any list handed over before is
/// translated as well.
///
/// Why: the pass ahead of a bake draw (`crate::draw` `State::early_textures`)
/// uploads into the bake's list every texture slot due at that moment, and a
/// slot that is not due any more was taken by a list recorded, and so
/// submitted, before. That holds when each call is translated at the call.
/// Translated later and several lists at a time, a list recorded after the
/// bake's (and submitted after it) could take a slot first: the bake then
/// sampled a texture whose upload had not run, blocks of coloured noise baked
/// into clothes for the whole scene (the opening of a new game). A frame has
/// a handful of bake draws.
fn in_order() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_THIN_BAKE").ok().as_deref().map(str::trim) {
        Some("0") => 0,
        Some("1") => 1,
        _ => 2,
    })
}

/// Whether a draw with `pipeline` bound is translated at the call
/// ([`in_order`]).
fn bakes(pipeline: This) -> bool {
    #[cfg(not(test))]
    let bakes = |p| crate::draw::bake_pipeline(p);
    #[cfg(test)]
    let bakes = |p| {
        let _ = crate::draw::bake_pipeline;
        p == tests::BAKE
    };
    in_order() > 0 && !pipeline.is_null() && bakes(pipeline)
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
    /// Calls are translated here, at the call ([`in_order`]).
    here: bool,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        let recording = Arc::new(Recording::new(kind));
        {
            let mut live = held(&LIVE);
            if live.len() >= 256 && live.len().is_power_of_two() {
                live.retain(|r| r.strong_count() > 0);
            }
            live.push(Arc::downgrade(&recording));
        }
        self.recording = Some(recording);
        self.closed = false;
        self.submitted = false;
        self.here = false;
        self.bound(bakes(pipeline));
        self.put(RESET, &[pipeline as u64]);
    }

    /// A pipeline is bound: whether one of the bake's ([`in_order`]). From
    /// one on calls are translated at the call, once what is due before is
    /// translated; from another one on they are written down again.
    fn bound(&mut self, bakes: bool) {
        if bakes == self.here || self.closed {
            return;
        }
        if !bakes {
            self.here = false;
            return;
        }
        let Some(recording) = self.recording.clone() else { return };
        self.hand_over();
        let began = std::time::Instant::now();
        if in_order() >= 2 {
            let live: Vec<Arc<Recording>> = held(&LIVE).iter().filter_map(std::sync::Weak::upgrade).collect();
            for other in live.iter().filter(|r| !Arc::ptr_eq(r, &recording)) {
                other.caught_up();
            }
        }
        recording.caught_up();
        STATS[5].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        self.here = true;
    }

    /// Translates what was written just now, here ([`Self::here`]).
    fn run_here(&mut self) {
        let Some(recording) = &self.recording else { return };
        let words = std::mem::take(&mut self.words);
        let draw = words.first().is_some_and(|&w| {
            let op = w & 0xffff;
            op == Plain::DRAW as u64 || op == Plain::DRAW_INDEXED as u64 || op == Plain::EXECUTE_INDIRECT as u64
        });
        STATS[4].fetch_add(u64::from(draw), Relaxed);
        recording.translate_one(words);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.here {
            self.run_here();
        } else if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.here {
            self.run_here();
        } else if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).take().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.all.push((words.as_ptr() as usize, words.len()));
            inner.chunks.push_back(words);
            inner.handed += 1;
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            held(&READY).push_back(Work::List(recording.clone()));
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
        if let Some(recording) = &self.recording {
            recording.split();
        }
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<SpareWords> = Mutex::new(SpareWords::new());

struct SpareWords {
    chunks: Vec<Vec<u64>>,
    capacity: usize,
}

impl SpareWords {
    const fn new() -> Self {
        Self { chunks: Vec::new(), capacity: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let words = self.chunks.pop()?;
        self.capacity -= words.capacity();
        Some(words)
    }

    fn give(&mut self, mut words: Vec<u64>) {
        let capacity = words.capacity();
        if self.chunks.len() < MAX_SPARE_CHUNKS
            && capacity <= 16 * CHUNK
            && capacity <= MAX_SPARE_WORDS - self.capacity
        {
            words.clear();
            self.capacity += capacity;
            self.chunks.push(words);
        }
    }
}

/// Recordings with words to translate.
static READY: Mutex<VecDeque<Work>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();
/// The recordings begun, for [`Front::bound`] (some are gone).
static LIVE: Mutex<Vec<std::sync::Weak<Recording>>> = Mutex::new(Vec::new());
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle; draws of the bake translated at the
/// call ([`in_order`]) and the microseconds the title waited before them.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// Microseconds of translating it, and its calls, so far.
    busy_us: AtomicU64,
    calls: AtomicU64,
    /// Of that, in calls of a millisecond or more: microseconds, calls
    /// (diagnostics, `VICTORY_THIN_OP_TIMES=1`).
    long_us: AtomicU64,
    long_calls: AtomicU64,
    /// When the title submitted it (for the wait from there to the end).
    submitted_at: Mutex<Option<std::time::Instant>>,
}

/// Since the last line: the longest translation of one list (microseconds)
/// and its calls, the longest time from a list's submission to the end of its
/// translation (microseconds), lists that took over 5 ms, and over 10.
/// Then of that longest one, the microseconds in calls of a millisecond or
/// more and those calls (diagnostics).
static LONGEST: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The title needs the open back list for a synchronous host API call.
    waiting_for_back: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// Streams handed over, and of them translated (in order).
    handed: u64,
    translated: u64,
    /// Threads waiting in [`Recording::caught_up`].
    waiters: u32,
    /// Every stream handed over, in order: where its words are and how
    /// many (they stay there until the recording is translated). A piece
    /// of the list ([`Recording::split`]) replays what the title set in
    /// the streams before it.
    all: Vec<(usize, usize)>,
    /// Some of it was translated at the title's call ([`Front::here`]): it
    /// is not split.
    here: bool,
    /// Split into pieces translated by several threads, while they are.
    split: Option<Split>,
}

/// A recording translated in pieces ([`Recording::split`]): its own list of
/// ours takes the first, a list of ours each of the others; when all are
/// translated they are joined to the first in order (`crate::list::join`).
struct Split {
    /// The lists of the pieces after the first (0: not translated yet).
    backs: Vec<usize>,
    /// Pieces not translated yet, the first among them.
    left: usize,
    /// The first piece is translated.
    first_done: bool,
    /// When it was split; per piece (the first too) microseconds from then:
    /// to its start, replaying state, translating, to its end; and its calls.
    began: std::time::Instant,
    times: Vec<[u64; 5]>,
}

/// Work for the threads that translate: what a recording has to translate,
/// or a piece of a recording split ([`Recording::split`]).
enum Work {
    List(Arc<Recording>),
    Piece(Piece),
}

impl Work {
    fn run(self) {
        match self {
            Work::List(recording) => recording.run(),
            Work::Piece(piece) => piece.run(),
        }
    }
}

/// A piece of a recording after its first: its streams, and where the
/// streams before it are, whose state it replays first.
struct Piece {
    recording: Arc<Recording>,
    /// 1 for the second piece, and so on.
    index: usize,
    before: Vec<(usize, usize)>,
    streams: Vec<Vec<u64>>,
    /// When the recording was split.
    split: std::time::Instant,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            busy_us: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            long_us: AtomicU64::new(0),
            long_calls: AtomicU64::new(0),
            submitted_at: Mutex::new(None),
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Translates what there is.
    fn run(&self) {
        loop {
            let (chunk, back) = {
                let mut inner = held(&self.inner);
                let Some(chunk) = inner.chunks.pop_front() else {
                    inner.scheduled = false;
                    if inner.waiting_for_back {
                        self.moved.notify_all();
                    }
                    if let Some(split) = inner.split.as_mut()
                        && !split.first_done
                    {
                        split.first_done = true;
                        let back = inner.back as This;
                        drop(inner);
                        // The first piece ends where the second begins.
                        #[cfg(not(test))]
                        super::close(back);
                        #[cfg(test)]
                        let _ = back;
                        self.piece_done(None);
                    }
                    return;
                };
                if inner.back == 0 {
                    inner.back = back_list(self.kind) as usize;
                }
                (chunk, inner.back as This)
            };
            let closed = self.translate_on(back, &chunk);
            self.translated(chunk, closed, true);
        }
    }

    /// A recording just closed by the title with much of it not translated
    /// yet: what is not is split into pieces that threads of ours translate
    /// at once, each on a list of ours of its own after replaying what the
    /// title set before it (`VICTORY_THIN_SPLIT`, streams; 0: never).
    ///
    /// Why: at a camera cut the title records 10,000 to 35,000 calls into
    /// one list, which one thread took 100 to 170 ms for (and 600 ms as the
    /// world appeared), with the card and the line of submissions waiting
    /// behind it, and the other threads idle.
    /// What a piece made ready of title memory by address, the later pieces
    /// leave to it (`crate::memory::piece`).
    /// shortcut: as two lists translated at once, a piece may find what an
    /// earlier piece of the same list will bring up to date already done.
    fn split(self: &Arc<Self>) {
        let least = split_least();
        let threads = THREADS.load(Relaxed).min(split_pieces());
        if least == 0 || threads < 2 {
            return;
        }
        let pieces = {
            let mut inner = held(&self.inner);
            let n = inner.chunks.len();
            #[cfg(feature = "diagnostics")]
            if inner.handed >= 32 {
                static SAID: AtomicU64 = AtomicU64::new(0);
                if SAID.fetch_add(1, Relaxed) < 400 {
                    tracing::info!(
                        handed = inner.handed,
                        pending = n,
                        translated = inner.translated,
                        here = inner.here,
                        scheduled = inner.scheduled,
                        "a long list closed (VICTORY_THIN_SPLIT)"
                    );
                }
            }
            if inner.here || inner.split.is_some() || inner.closed || n < least || self.abandoned.load(Acquire) {
                return;
            }
            // Lists of mostly dispatches (the ray-tracing structure builder's)
            // are left whole: their dispatches make title memory ready under
            // one lock (`crate::memory::ready`), and pieces of them only waited
            // for each other there (109 ms a frame of 197 in calls over a
            // millisecond, run split-op).
            let (mut draws, mut dispatches) = (0usize, 0usize);
            for stream in &inner.chunks {
                let mut i = 0;
                while i < stream.len() {
                    let op = stream[i] & 0xffff;
                    if op == Plain::DISPATCH as u64 || op == Plain::DISPATCH_X as u64 {
                        dispatches += 1;
                    } else if op == Plain::EXECUTE_INDIRECT as u64
                        || op == Plain::DRAW as u64
                        || op == Plain::DRAW_INDEXED as u64
                        || op == Plain::DISPATCH_MESH as u64
                    {
                        draws += 1;
                    }
                    i += 1 + (stream[i] >> 16) as usize;
                }
            }
            if dispatches > draws && !split_compute() {
                SPLITS[3].fetch_add(1, Relaxed);
                return;
            }
            let size = n.div_ceil(threads).max(least / 2).max(1);
            let count = n.div_ceil(size);
            if count < 2 {
                return;
            }
            let first = inner.all.len() - n;
            let tail: Vec<Vec<u64>> = inner.chunks.drain(size..).collect();
            let mut pieces = Vec::with_capacity(count - 1);
            let mut streams = tail.into_iter();
            for index in 1..count {
                let from = first + index * size;
                let take = size.min(n - index * size);
                pieces.push(Piece {
                    recording: self.clone(),
                    index,
                    before: inner.all[..from].to_vec(),
                    streams: streams.by_ref().take(take).collect(),
                    split: std::time::Instant::now(),
                });
            }
            #[cfg(not(test))]
            if inner.back == 0 {
                inner.back = back_list(self.kind) as usize;
            }
            inner.split = Some(Split {
                backs: vec![0; count - 1],
                left: count,
                first_done: false,
                began: std::time::Instant::now(),
                times: vec![[0; 5]; count],
            });
            (pieces, inner.back as This)
        };
        let (pieces, main) = pieces;
        #[cfg(not(test))]
        if let Some(host) = super::host_list(main) {
            crate::memory::piece(host, Arc::as_ptr(self) as usize, 0);
        }
        #[cfg(test)]
        let _ = main;
        SPLITS[0].fetch_add(1, Relaxed);
        SPLITS[1].fetch_add(pieces.len() as u64 + 1, Relaxed);
        {
            let mut ready = held(&READY);
            // Ahead of lists still being recorded: this one is closed, and
            // submitted soon if not already.
            for piece in pieces.into_iter().rev() {
                ready.push_front(Work::Piece(piece));
            }
        }
        WORK.notify_all();
    }

    /// A piece is translated: the first (`None`), or a later one, with its
    /// list of ours and the streams it translated. When it was the last
    /// one, the pieces are joined in order and the recording is done.
    fn piece_done(&self, piece: Option<(usize, This, Vec<Vec<u64>>, [u64; 5])>) {
        let mut inner = held(&self.inner);
        if piece.is_none()
            && let Some(split) = inner.split.as_mut()
        {
            split.times[0][3] = split.began.elapsed().as_micros() as u64;
        }
        if let Some((index, back, streams, times)) = piece {
            if let Some(split) = inner.split.as_mut() {
                split.times[index] = times;
            }
            let n = streams.len() as u64;
            inner.kept.extend(streams);
            inner.translated += n;
            if inner.waiters > 0 {
                self.moved.notify_all();
            }
            if let Some(split) = inner.split.as_mut() {
                split.backs[index - 1] = back as usize;
            }
        }
        let Some(split) = inner.split.as_mut() else { return };
        split.left -= 1;
        if split.left > 0 {
            return;
        }
        let Some(split) = inner.split.take() else { return };
        let main = inner.back as This;
        let calls = self.calls.load(Relaxed);
        drop(inner);
        #[cfg(feature = "diagnostics")]
        {
            static SAID: AtomicU64 = AtomicU64::new(0);
            if calls >= 4000 && SAID.fetch_add(1, Relaxed) < 300 {
                let ms = |us: u64| us as f64 / 1000.0;
                let pieces: Vec<String> = split
                    .times
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        if i == 0 {
                            format!("first: ended {:.1}", ms(t[3]))
                        } else {
                            format!(
                                "{i}: began {:.1}, replayed {:.1}, translated {:.1} ({} calls), ended {:.1}",
                                ms(t[0]),
                                ms(t[1]),
                                ms(t[2]),
                                t[4],
                                ms(t[3])
                            )
                        }
                    })
                    .collect();
                tracing::info!(
                    "a list translated in pieces (VICTORY_THIN_SPLIT): {} calls, {:.1} ms of all threads, joined {:.1} ms after the split; ms from the split, {}",
                    calls,
                    ms(self.busy_us.load(Relaxed)),
                    ms(split.began.elapsed().as_micros() as u64),
                    pieces.join("; ")
                );
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = calls;
        #[cfg(not(test))]
        crate::memory::pieces_done(std::ptr::from_ref(self) as usize);
        for back in split.backs {
            #[cfg(not(test))]
            if !super::join(main, back as This) {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("a piece of a list translated by several threads could not be joined: it is left out"));
            }
            held(&BACKS).push(back);
        }
        self.closed_now(held(&self.inner));
    }

    /// Waits until all that was handed over of it by now is translated.
    fn caught_up(&self) {
        let mut inner = held(&self.inner);
        let target = inner.handed;
        inner.waiters += 1;
        while inner.translated < target {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
        inner.waiters -= 1;
    }

    /// Translates `words` here: nothing of it is handed over nor being
    /// translated elsewhere ([`Front::here`]).
    fn translate_one(&self, words: Vec<u64>) {
        let back = {
            let mut inner = held(&self.inner);
            inner.here = true;
            if inner.back == 0 {
                inner.back = back_list(self.kind) as usize;
            }
            inner.back as This
        };
        let closed = self.translate_on(back, &words);
        self.translated(words, closed, false);
    }

    /// [`translate`] of a stream, counted; whether it closed the list.
    fn translate_on(&self, back: This, stream: &[u64]) -> bool {
        self.translate_counted(back, stream).1
    }

    /// [`Self::translate_on`]: its calls, and whether it closed the list.
    fn translate_counted(&self, back: This, stream: &[u64]) -> (u64, bool) {
        let began = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        LONG_HERE.set((0, 0));
        #[cfg(not(test))]
        let (calls, closed) = translate(back, stream, || self.abandoned.load(Acquire));
        #[cfg(feature = "diagnostics")]
        {
            let (us, n) = LONG_HERE.get();
            self.long_us.fetch_add(us, Relaxed);
            self.long_calls.fetch_add(n, Relaxed);
        }
        #[cfg(test)]
        let (calls, closed) = tests::translate(back, stream);
        let us = began.elapsed().as_micros() as u64;
        STATS[0].fetch_add(calls, Relaxed);
        STATS[1].fetch_add(us, Relaxed);
        self.busy_us.fetch_add(us, Relaxed);
        self.calls.fetch_add(calls, Relaxed);
        (calls, closed)
    }

    /// A stream is translated (`handed`: one that was handed over).
    fn translated(&self, chunk: Vec<u64>, closed: bool, handed: bool) {
        let mut inner = held(&self.inner);
        inner.kept.push(chunk);
        if handed {
            inner.translated += 1;
            if inner.waiters > 0 {
                self.moved.notify_all();
            }
        }
        if closed {
            self.closed_now(inner);
        }
    }

    /// Translated to its end, the last call closed it.
    fn closed_now(&self, mut inner: std::sync::MutexGuard<'_, Inner>) {
        {
            inner.closed = true;
            let kept = std::mem::take(&mut inner.kept);
            self.done.store(true, Release);
            self.moved.notify_all();
            drop(inner);
            let busy = self.busy_us.load(Relaxed);
            if busy > LONGEST[0].fetch_max(busy, Relaxed) {
                LONGEST[1].store(self.calls.load(Relaxed), Relaxed);
                LONGEST[5].store(self.long_us.load(Relaxed), Relaxed);
                LONGEST[6].store(self.long_calls.load(Relaxed), Relaxed);
            }
            if let Some(at) = *held(&self.submitted_at) {
                LONGEST[2].fetch_max(at.elapsed().as_micros() as u64, Relaxed);
            }
            if busy > 5_000 {
                LONGEST[3].fetch_add(1, Relaxed);
            }
            if busy > 10_000 {
                LONGEST[4].fetch_add(1, Relaxed);
            }
            give_back(kept);
            STATS[2].fetch_add(1, Relaxed);
            // (Not in the tests, which have no line.)
            #[cfg(test)]
            let _ = crate::queue::line_moved;
            #[cfg(not(test))]
            crate::queue::line_moved();
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)));
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            held(&BACKS).push(inner.back);
        }
    }
}

impl Piece {
    fn run(self) {
        let Piece { recording, index, before, streams, split } = self;
        let back = back_list(recording.kind);
        let began = std::time::Instant::now();
        let since = |t: std::time::Instant| t.duration_since(split).as_micros() as u64;
        #[cfg(not(test))]
        {
            replay(back, &before);
            if let Some(host) = super::host_list(back) {
                crate::memory::piece(host, Arc::as_ptr(&recording) as usize, index);
            }
        }
        #[cfg(test)]
        let _ = before;
        let replayed = std::time::Instant::now();
        SPLITS[2].fetch_add(replayed.duration_since(began).as_micros() as u64, Relaxed);
        let (mut calls, mut closed) = (0, false);
        for stream in &streams {
            let (n, c) = recording.translate_counted(back, stream);
            calls += n;
            closed |= c;
        }
        if !closed {
            // It ends where the next piece begins.
            #[cfg(not(test))]
            super::close(back);
        }
        let ended = std::time::Instant::now();
        let times = [
            since(began),
            replayed.duration_since(began).as_micros() as u64,
            ended.duration_since(replayed).as_micros() as u64,
            since(ended),
            calls,
        ];
        recording.piece_done(Some((index, back, streams, times)));
    }
}

/// The streams' calls that set state, done on `list` (a list of ours just
/// taken, which the first stream resets): those that only set the draw
/// state in order, of those the host list is given at once only the last of
/// each kind. Draws, copies, barriers, waits and the like are left out; the
/// upload memory named is the first translation's to take.
#[cfg(not(test))]
fn replay(list: This, streams: &[(usize, usize)]) {
    const ONCE: [u64; 7] = [
        Plain::TOPOLOGY as u64,
        Plain::STENCIL_REF as u64,
        Plain::DEPTH_BOUNDS as u64,
        VIEWPORTS,
        SCISSORS,
        BLEND_FACTOR,
        TARGETS,
    ];
    let mut last: [Option<(usize, usize, usize)>; 7] = [None; 7];
    for (s, &(at, len)) in streams.iter().enumerate() {
        // SAFETY: a stream handed over by this recording, kept until it is
        // translated, which waits for this piece.
        let stream = unsafe { std::slice::from_raw_parts(at as *const u64, len) };
        let mut i = 0;
        while i < stream.len() {
            let (op, n) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
            let w = &stream[i + 1..i + 1 + n];
            if let Some(k) = ONCE.iter().position(|&o| o == op) {
                last[k] = Some((s, i + 1, n));
            } else if op == RESET
                || op == HEAPS
                || op == COMPUTE_CONSTANTS
                || op == GRAPHICS_CONSTANTS
                || op == INDEX_BUFFER
                || op == VERTEX_BUFFERS
            {
                run_other(list, op, w);
            } else if op == Plain::COMPUTE_TABLE as u64
                || op == Plain::GRAPHICS_TABLE as u64
                || op == Plain::COMPUTE_CONSTANT as u64
                || op == Plain::GRAPHICS_CONSTANT as u64
                || op == Plain::COMPUTE_VIEW as u64
                || op == Plain::GRAPHICS_VIEW as u64
                || op == Plain::SET_PIPELINE as u64
            {
                run_plain(op, list, w);
            }
            i += 1 + n;
        }
    }
    for (k, found) in last.iter().enumerate() {
        let Some((s, from, n)) = *found else { continue };
        let (at, len) = streams[s];
        // SAFETY: as above.
        let stream = unsafe { std::slice::from_raw_parts(at as *const u64, len) };
        let w = &stream[from..from + n];
        if !run_plain(ONCE[k], list, w) {
            run_other(list, ONCE[k], w);
        }
    }
}

/// The streams not translated yet from which a list the title closes is
/// split ([`Recording::split`]; `VICTORY_THIN_SPLIT`, 0: never; 32 a good start).
fn split_least() -> usize {
    static LEAST: OnceLock<usize> = OnceLock::new();
    *LEAST.get_or_init(|| std::env::var("VICTORY_THIN_SPLIT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// The most pieces a list is split into (`VICTORY_THIN_SPLIT_PIECES`, 4).
fn split_pieces() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_THIN_SPLIT_PIECES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4)
    })
}

/// Whether lists of mostly dispatches are split too
/// (`VICTORY_THIN_SPLIT_COMPUTE=1`; [`Recording::split`]).
fn split_compute() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_SPLIT_COMPUTE").is_some_and(|v| v == "1"))
}

/// The threads that translate.
static THREADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Since the last line: lists split, their pieces, the microseconds pieces
/// replayed state, and lists of mostly dispatches left whole
/// ([`Recording::split`]).
static SPLITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn give_back(streams: impl IntoIterator<Item = Vec<u64>>) {
    let mut words = held(&WORDS);
    for stream in streams {
        words.give(stream);
    }
}

/// A list of ours, closed (in the tests: none).
#[cfg(test)]
fn back_list(_kind: u32) -> This {
    std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast()
}

/// A list of ours, closed.
#[cfg(not(test))]
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    super::close(list);
    list
}

fn start() {
    let threads = std::env::var("VICTORY_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8usize).clamp(1, 32);
    THREADS.store(threads, Relaxed);
    for i in 0..threads {
        let worker = move || {
            crate::cores::keep_many_on_fast_cores("victory-list");
            crate::queue::no_drain_here();
            loop {
                let work = {
                    let mut ready = held(&READY);
                    loop {
                        match ready.pop_front() {
                            Some(w) => break w,
                            None => ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner()),
                        }
                    }
                };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(threads, "list calls are written down and translated by threads of ours (VICTORY_THIN=1)");
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            front.close();
            front.submitted = true;
            if let Some(r) = &front.recording {
                *held(&r.submitted_at) = Some(std::time::Instant::now());
            }
            front.recording.clone()
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}; bake draws translated at the call {:.2} ({:.0} since the last line), the title waited {:.2} ms a frame before them (VICTORY_THIN_BAKE={})",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3],
        s[4],
        s[4] * frames,
        s[5] / 1000.0,
        in_order()
    );
    if split_least() > 0 {
        let p: Vec<u64> = SPLITS.iter().map(|s| s.swap(0, Relaxed)).collect();
        tracing::info!(
            "lists split for several threads since the last line (VICTORY_THIN_SPLIT={}): {} in {} pieces, {:.1} ms replaying state; {} of mostly dispatches left whole",
            split_least(),
            p[0],
            p[1],
            p[2] as f64 / 1000.0,
            p[3]
        );
    }
    #[cfg(feature = "diagnostics")]
    op_line(frames);
    let l: Vec<u64> = LONGEST.iter().map(|s| s.swap(0, Relaxed)).collect();
    tracing::info!(
        "the longest list translated since the last line (VICTORY_THIN): {:.1} ms busy in {} calls; the longest from a list's submission to the end of its translation {:.1} ms; per frame {:.2} lists over 5 ms, {:.2} over 10; of the longest {:.1} ms in {} calls of a millisecond or more (VICTORY_THIN_OP_TIMES)",
        l[0] as f64 / 1000.0,
        l[1],
        l[2] as f64 / 1000.0,
        l[3] as f64 / frames,
        l[4] as f64 / frames,
        l[5] as f64 / 1000.0,
        l[6],
    );
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Lets a host API record at the current position of the title's open list.
/// The caller is the sole writer of this list until its API call returns.
/// Only preceding chunks of this recording have to finish translation.
pub(crate) fn for_external(this: This) -> Option<This> {
    if this.is_null() {
        return None;
    }
    if super::host_list(this).is_some() {
        return Some(this);
    }
    let front = front(this);
    if front.closed {
        return None;
    }
    front.hand_over();
    let recording = front.recording.as_ref()?;
    let mut inner = held(&recording.inner);
    if inner.scheduled {
        inner.waiting_for_back = true;
        inner = recording.moved.wait_while(inner, |i| i.scheduled).unwrap_or_else(|e| e.into_inner());
        inner.waiting_for_back = false;
    }
    (inner.back != 0).then_some(inner.back as This)
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE put_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u64);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
}

/// Diagnostics (`VICTORY_THIN_OP_TIMES=1`): per kind of call, the calls our
/// threads translated, the nanoseconds, those of half a millisecond or more,
/// and the longest; logged with the frame line ([`op_line`]).
#[cfg(feature = "diagnostics")]
static OP_TIMES: [[AtomicU64; 4]; 64] = [const { [const { AtomicU64::new(0) }; 4] }; 64];

#[cfg(feature = "diagnostics")]
fn op_times_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_OP_TIMES").is_some_and(|v| v == "1"))
}

#[cfg(feature = "diagnostics")]
fn op_timed(op: u64, took: std::time::Duration) {
    let ns = took.as_nanos() as u64;
    // What a long call spent its time in ([`LONG`]).
    let mut spans = Vec::new();
    let outer_ns = crate::timeline::ledger_take_ns(&mut spans);
    let outer = outer_ns / 1000;
    // Every call, by kind and span ([`ALL`], a thread's share added in now
    // and then).
    ALL_HERE.with_borrow_mut(|here| {
        let e = here.ops.entry(op).or_default();
        e.0 += ns;
        e.1 += outer_ns.min(ns);
        e.2 += 1;
        for &(name, t) in &spans {
            let s = here.by.entry((op, name)).or_default();
            s.0 += t;
            s.1 += 1;
        }
        here.calls += 1;
        if here.calls >= 512 {
            let mut all = held(&ALL);
            for (op, (t, inside, n)) in std::mem::take(&mut here.ops) {
                let e = all.ops.entry(op).or_default();
                e.0 += t;
                e.1 += inside;
                e.2 += n;
            }
            for (key, (t, n)) in std::mem::take(&mut here.by) {
                let e = all.by.entry(key).or_default();
                e.0 += t;
                e.1 += n;
            }
            here.calls = 0;
        }
    });
    let spans: Vec<(&'static str, u64)> = spans.into_iter().map(|(n, t)| (n, t / 1000)).collect();
    if ns >= LONG_NS {
        let us = ns / 1000;
        LONG_HERE.set((LONG_HERE.get().0 + us, LONG_HERE.get().1 + 1));
        let mut long = held(&LONG);
        long.calls += 1;
        long.us += us;
        long.spans_us += outer.min(us);
        *long.ops.entry(op).or_default() += us;
        for (name, t) in spans {
            let e = long.by.entry(name).or_default();
            e.0 += t;
            e.1 += 1;
        }
    }
    let t = &OP_TIMES[(op as usize).min(63)];
    t[0].fetch_add(1, Relaxed);
    t[1].fetch_add(ns, Relaxed);
    if ns >= 500_000 {
        t[2].fetch_add(1, Relaxed);
    }
    t[3].fetch_max(ns, Relaxed);
}

/// The calls' names by number ([`Plain`]'s order, then those after it).
#[cfg(feature = "diagnostics")]
const OP_NAMES: [&str; 46] = [
    "topology", "stencil_ref", "depth_bounds", "compute_table", "graphics_table", "compute_constant", "graphics_constant",
    "compute_view", "graphics_view", "set_pipeline", "draw", "draw_indexed", "dispatch", "dispatch_x", "dispatch_mesh",
    "dispatch_mesh_x", "copy_buffer", "copy_resource", "copy_resource_x", "copy_memory", "resolve", "resolve_queries",
    "execute_indirect", "write32", "write64", "wait_value", "wait_value64", "sync", "reset", "close", "upload", "barrier",
    "barrier_groups", "viewports", "scissors", "blend_factor", "heaps", "compute_constants", "graphics_constants",
    "index_buffer", "vertex_buffers", "targets", "clear_rtv", "clear_dsv", "copy_texture", "?",
];

/// Calls of a millisecond or more ([`op_timed`]).
#[cfg(feature = "diagnostics")]
const LONG_NS: u64 = 1_000_000;

/// Diagnostics (`VICTORY_THIN_OP_TIMES=1`), since the last line: the calls our
/// threads took a millisecond or more to translate, their microseconds, of
/// them inside spans of ours (`crate::timeline::span`, the outermost), per
/// kind of call, and per span (microseconds, calls it was in).
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Long {
    calls: u64,
    us: u64,
    spans_us: u64,
    ops: std::collections::BTreeMap<u64, u64>,
    by: std::collections::BTreeMap<&'static str, (u64, u64)>,
}

#[cfg(feature = "diagnostics")]
static LONG: Mutex<Long> = Mutex::new(Long {
    calls: 0,
    us: 0,
    spans_us: 0,
    ops: std::collections::BTreeMap::new(),
    by: std::collections::BTreeMap::new(),
});

/// Diagnostics (`VICTORY_THIN_OP_TIMES=1`), since the last line: every call
/// our threads translated, per kind (nanoseconds, of them inside spans of
/// ours, calls), and per kind and span (nanoseconds, calls it was in).
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct All {
    calls: u64,
    ops: std::collections::BTreeMap<u64, (u64, u64, u64)>,
    by: std::collections::BTreeMap<(u64, &'static str), (u64, u64)>,
}

#[cfg(feature = "diagnostics")]
static ALL: Mutex<All> = Mutex::new(All {
    calls: 0,
    ops: std::collections::BTreeMap::new(),
    by: std::collections::BTreeMap::new(),
});

#[cfg(feature = "diagnostics")]
thread_local! {
    /// This thread's share of [`ALL`] not yet added in.
    static ALL_HERE: std::cell::RefCell<All> = std::cell::RefCell::new(All::default());
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// The long calls of the stream being translated here: microseconds, calls.
    static LONG_HERE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(feature = "diagnostics")]
fn op_line(frames: f64) {
    if !op_times_on() {
        return;
    }
    {
        let long = std::mem::take(&mut *held(&LONG));
        let mut ops: Vec<(u64, u64)> = long.ops.into_iter().collect();
        ops.sort_by_key(|&(_, us)| std::cmp::Reverse(us));
        let ops: Vec<String> = ops
            .iter()
            .take(5)
            .map(|&(op, us)| format!("{} {:.2}", OP_NAMES.get(op as usize).copied().unwrap_or("?"), us as f64 / 1000.0 / frames))
            .collect();
        let mut by: Vec<(&str, (u64, u64))> = long.by.into_iter().collect();
        by.sort_by_key(|&(_, (us, _))| std::cmp::Reverse(us));
        let by: Vec<String> = by
            .iter()
            .take(18)
            .map(|&(name, (us, n))| format!("{name} {:.2} ms in {:.1}", us as f64 / 1000.0 / frames, n as f64 / frames))
            .collect();
        tracing::info!(
            "long list calls per frame (VICTORY_THIN_OP_TIMES): {:.1} of a millisecond or more, {:.2} ms, {:.2} ms of it in spans of ours; by kind: {}; by span: {}",
            long.calls as f64 / frames,
            long.us as f64 / 1000.0 / frames,
            long.spans_us as f64 / 1000.0 / frames,
            ops.join(", "),
            by.join("; ")
        );
    }
    {
        let all = std::mem::take(&mut *held(&ALL));
        let mut ops: Vec<(u64, (u64, u64, u64))> = all.ops.into_iter().collect();
        ops.sort_by_key(|&(_, (t, ..))| std::cmp::Reverse(t));
        for &(op, (t, inside, n)) in ops.iter().take(4) {
            let mut by: Vec<(&str, (u64, u64))> = all.by.iter().filter(|((o, _), _)| *o == op).map(|(&(_, name), &v)| (name, v)).collect();
            by.sort_by_key(|&(_, (t, _))| std::cmp::Reverse(t));
            let by: Vec<String> = by
                .iter()
                .take(16)
                .map(|&(name, (t, k))| format!("{name} {:.2} ms in {:.0} ({:.1} us each)", t as f64 / 1e6 / frames, k as f64 / frames, t as f64 / 1e3 / k.max(1) as f64))
                .collect();
            tracing::info!(
                "every {} call our threads translated, per frame (VICTORY_THIN_OP_TIMES): {:.2} ms in {:.0} ({:.1} us each), {:.2} ms of it outside spans of ours; by span: {}",
                OP_NAMES.get(op as usize).copied().unwrap_or("?"),
                t as f64 / 1e6 / frames,
                n as f64 / frames,
                t as f64 / 1e3 / n.max(1) as f64,
                t.saturating_sub(inside) as f64 / 1e6 / frames,
                by.join("; ")
            );
        }
    }
    let mut all: Vec<(usize, [u64; 4])> =
        OP_TIMES.iter().enumerate().map(|(i, t)| (i, [0, 1, 2, 3].map(|k| t[k].swap(0, Relaxed)))).filter(|(_, t)| t[0] > 0).collect();
    all.sort_by_key(|(_, t)| std::cmp::Reverse(t[1]));
    let parts: Vec<String> = all
        .iter()
        .take(10)
        .map(|(i, t)| {
            format!(
                "{} {:.2} ms in {:.0} ({:.2} over 0.5 ms, longest {:.2})",
                OP_NAMES.get(*i).copied().unwrap_or("?"),
                t[1] as f64 / 1e6 / frames,
                t[0] as f64 / frames,
                t[2] as f64 / frames,
                t[3] as f64 / 1e6
            )
        })
        .collect();
    tracing::info!("list calls our threads translated, by kind, per frame (VICTORY_THIN_OP_TIMES): {}", parts.join("; "));
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn set_pipeline(this: This, pipeline: This) {
    // Before it is written down: the bind is the first call translated at
    // the call, or the first written down again ([`in_order`]).
    front(this).bound(bakes(pipeline));
    put_pipeline(this, pipeline);
}
extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "system" fn barrier_groups(this: This, count: u32, _groups: *const u8) {
    // Diagnostics: what the groups ask for, counted here, where the title's
    // structures are still there (`VICTORY_BARRIER_GROUPS_LOG`).
    #[cfg(feature = "diagnostics")]
    if count > 0 {
        super::count_groups(count, _groups);
    }
    front(this).put(BARRIER_GROUPS, &[u64::from(count)]);
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Makes the calls of a stream on `list`: how many, and whether the last one
/// closed it. Once `left` says so only what must not be lost is done.
#[cfg_attr(test, allow(dead_code))] // (the tests translate with `tests::translate`)
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    // Diagnostics: the call under way and when it began ([`op_timed`]).
    #[cfg(feature = "diagnostics")]
    let mut timing: Option<(u64, std::time::Instant)> = None;
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        #[cfg(feature = "diagnostics")]
        if op_times_on() {
            let now = std::time::Instant::now();
            if let Some((was, at)) = timing.replace((op, now)) {
                op_timed(was, now.duration_since(at));
            }
            crate::timeline::ledger_start();
        }
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if run_plain(op, list, w) {
            continue;
        }
        if run_other(list, op, w) {
            closed = true;
        }
    }
    #[cfg(feature = "diagnostics")]
    if let Some((was, at)) = timing {
        op_timed(was, at.elapsed());
    }
    (calls, closed)
}

/// The calls other than [`Plain`] ones and [`UPLOAD`], done on `list`:
/// whether it was the close.
#[cfg_attr(test, allow(dead_code))]
fn run_other(list: This, op: u64, w: &[u64]) -> bool {
    let n = w.first().map_or(0, |&n| n as usize);
    match op {
        RESET => {
            // (Only whether there is an allocator is looked at.)
            let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
            super::reset(list, allocator, w[0] as This);
        }
        CLOSE => {
            super::close(list);
            return true;
        }
        BARRIER => {
            super::barrier(list, n as u32, at_or(w, 1));
        }
        BARRIER_GROUPS => super::barrier_groups(list, n as u32, std::ptr::null()),
        VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
        SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
        BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
        HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
        COMPUTE_CONSTANTS => {
            state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
        }
        GRAPHICS_CONSTANTS => {
            state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
        }
        INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
        VERTEX_BUFFERS => {
            let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
            state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
        }
        TARGETS => {
            let mut handles = [0u64; 8];
            let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
            for (k, h) in handles.iter_mut().enumerate().take(n) {
                if w[1] >> k & 1 != 0 {
                    *h = place(k);
                }
            }
            let depth = if w[2] != 0 { place(n) } else { 0 };
            state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
        }
        CLEAR_RTV => {
            super::clear_rtv(
                list,
                w[1..].as_ptr() as u64,
                at_or(w, 1 + RECORD),
                n as u32,
                at(w, 1 + RECORD + 2, n),
            );
        }
        CLEAR_DSV => {
            super::clear_dsv(
                list,
                w[3..].as_ptr() as u64,
                w[1] as u32,
                Word::unword(w[2]),
                (w[1] >> 32) as u8,
                n as u32,
                at(w, 3 + RECORD, n),
            );
        }
        COPY_TEXTURE => {
            let step = size_of::<CopyLocation>().div_ceil(8);
            let boxed = (w[1] >> 32) as usize;
            super::copy_texture_region(
                list,
                at_or(w, 2),
                w[0] as u32,
                (w[0] >> 32) as u32,
                w[1] as u32,
                at_or(w, 2 + step),
                at(w, 2 + 2 * step, boxed),
            );
        }
        _ => {}
    }
    false
}

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The pipeline the tests take for one of the bake's.
    pub(super) const BAKE: This = 0x1000 as This;

    /// What the tests' translation saw: the value of each `TOPOLOGY` call,
    /// and whether the title's thread translated it.
    static LOG: Mutex<Vec<(u64, bool)>> = Mutex::new(Vec::new());
    thread_local! { static TITLE: Cell<bool> = const { Cell::new(false) }; }

    /// [`super::translate`] in the tests: no list is made, the calls are
    /// written into [`LOG`].
    pub(super) fn translate(_list: This, stream: &[u64]) -> (u64, bool) {
        let (mut i, mut calls, mut closed) = (0, 0, false);
        while i < stream.len() {
            let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
            let w = &stream[i + 1..i + 1 + len];
            i += 1 + len;
            calls += 1;
            if op == CLOSE {
                closed = true;
            } else if op == Plain::TOPOLOGY as u64 {
                held(&LOG).push((w[0], TITLE.get()));
            }
        }
        (calls, closed)
    }

    /// A list that binds a pipeline of the bake is translated at the
    /// title's calls from there on, after what it and other lists handed
    /// over before, and written down again once it binds another; the
    /// other lists are not.
    #[test]
    fn a_bake_is_translated_at_the_call_after_what_came_before() {
        TITLE.set(true);
        let stop = Arc::new(AtomicBool::new(false));
        // A slow thread of ours.
        let worker = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                loop {
                    let next = {
                        let ready = held(&READY);
                        let (mut ready, _) = WORK
                            .wait_timeout_while(ready, std::time::Duration::from_millis(10), |r| r.is_empty())
                            .unwrap_or_else(|e| e.into_inner());
                        ready.pop_front()
                    };
                    match next {
                        Some(r) => {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                            r.run();
                        }
                        None if stop.load(Acquire) => break,
                        None => {}
                    }
                }
            })
        };
        let topology = Plain::TOPOLOGY as u64;
        let (mut a, mut b) = (Front::default(), Front::default());
        a.begin(0, std::ptr::null());
        b.begin(0, std::ptr::null());
        b.put(topology, &[1]);
        b.hand_over();
        a.put(topology, &[2]);
        assert!(held(&LOG).is_empty());
        a.bound(bakes(BAKE));
        {
            let mut log = held(&LOG).clone();
            log.sort();
            assert_eq!(log, [(1, false), (2, false)]);
        }
        a.put(topology, &[3]);
        assert_eq!(held(&LOG).last(), Some(&(3, true)));
        b.put(topology, &[4]);
        a.bound(bakes(std::ptr::null()));
        a.put(topology, &[5]);
        assert_eq!(held(&LOG).len(), 3);
        a.close();
        b.close();
        a.recording.as_ref().unwrap().wait();
        b.recording.as_ref().unwrap().wait();
        let log = held(&LOG).clone();
        assert_eq!(log.len(), 5);
        assert!(log[3..].contains(&(4, false)) && log[3..].contains(&(5, false)));
        stop.store(true, Release);
        worker.join().unwrap();
    }

    #[test]
    fn spare_streams_have_a_capacity_ceiling_and_can_be_reused() {
        let mut pool = SpareWords::new();
        let large = 16 * CHUNK;
        for _ in 0..=MAX_SPARE_WORDS / large {
            pool.give(Vec::with_capacity(large));
        }
        assert_eq!(pool.capacity, MAX_SPARE_WORDS);
        assert_eq!(pool.chunks.len(), MAX_SPARE_WORDS / large);
        let mut reused = pool.take().unwrap();
        assert_eq!(pool.capacity, MAX_SPARE_WORDS - large);
        reused.push(42);
        pool.give(reused);
        assert_eq!(pool.capacity, MAX_SPARE_WORDS);
        assert!(pool.take().unwrap().is_empty());
    }

    #[test]
    fn spare_streams_keep_room_for_the_usual_chunks() {
        let mut pool = SpareWords::new();
        for _ in 0..=MAX_SPARE_CHUNKS {
            pool.give(Vec::with_capacity(CHUNK + 256));
        }
        assert_eq!(pool.chunks.len(), MAX_SPARE_CHUNKS);
        assert_eq!(pool.capacity, MAX_SPARE_CHUNKS * (CHUNK + 256));
    }

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(slot[1], 99);
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }
}
