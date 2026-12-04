//! The input callback must not allocate: it runs on the device's real-time thread.
//!
//! This binary installs a counting global allocator and runs the engine's real
//! input callback (the closure a backend receives) through both of its paths: the
//! normal one, where the block goes into the ring, and the overflow one, where the
//! block is dropped and a gap is reported.

use oldaw_engine::testing::{CaptureRig, PlaybackRig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct CountingAllocator;

thread_local! {
    /// Set on the thread whose heap use is being measured. Const-initialized and
    /// without a destructor, so reading it never allocates.
    static WATCHED: Cell<bool> = const { Cell::new(false) };
    /// Allocations, reallocations and frees made by this thread while watched.
    /// Per thread, so that tests running in parallel never see each other's calls.
    static HEAP_CALLS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    if WATCHED.try_with(Cell::get).unwrap_or(false) {
        let _ = HEAP_CALLS.try_with(|calls| calls.set(calls.get() + 1));
    }
}

// SAFETY: every method forwards to the system allocator unchanged; the counter
// touches only an atomic and a const-initialized thread-local.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count();
        // SAFETY: `ptr` was returned by `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: `ptr` was returned by `System.alloc` with this layout.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Run `f` and return how many heap calls this thread made meanwhile.
fn heap_calls_during(f: impl FnOnce()) -> u64 {
    let before = HEAP_CALLS.get();
    WATCHED.set(true);
    f();
    WATCHED.set(false);
    HEAP_CALLS.get() - before
}

#[test]
fn the_counter_sees_allocations() {
    let calls = heap_calls_during(|| {
        let v: Vec<u64> = Vec::with_capacity(32);
        std::hint::black_box(&v);
    });
    assert!(calls >= 2, "an allocation and a free, got {calls}");
}

#[test]
fn the_input_callback_never_touches_the_heap() {
    const CHANNELS: usize = 64;
    const BLOCK_FRAMES: usize = 512;
    const RATE: u32 = 48_000;

    // A one-second ring: 93 blocks fit, the rest overflow.
    let mut rig = CaptureRig::new(CHANNELS, RATE, 1.0);
    let capacity = rig.capacity_frames();
    let block: Vec<f32> = (0..BLOCK_FRAMES * CHANNELS)
        .map(|i| (i % 200) as f32 / 200.0 - 0.5)
        .collect();
    let odd_block = &block[..(BLOCK_FRAMES / 3) * CHANNELS];

    // Steady state: the writer keeps up.
    for _ in 0..8 {
        (rig.callback)(&block);
    }
    assert_eq!(rig.drain(), (8 * BLOCK_FRAMES as u64, 0));

    let blocks = 2 * capacity as usize / BLOCK_FRAMES + 50;
    let calls = heap_calls_during(|| {
        for i in 0..blocks {
            // Devices do not always deliver the nominal block size.
            if i % 7 == 3 {
                (rig.callback)(odd_block);
            } else {
                (rig.callback)(&block);
            }
        }
    });
    assert_eq!(calls, 0, "the input callback used the heap {calls} times");

    // Both paths ran: blocks went into the ring until it was full, the rest were
    // dropped whole and reported as a gap.
    let stats = rig.stats();
    let delivered = 8 * BLOCK_FRAMES as u64
        + (0..blocks)
            .map(|i| if i % 7 == 3 { BLOCK_FRAMES / 3 } else { BLOCK_FRAMES } as u64)
            .sum::<u64>();
    assert_eq!(stats.stream_frames, delivered);
    assert_eq!(stats.callbacks, 8 + blocks as u64);
    assert_eq!(stats.pushed_frames + stats.dropped_frames, delivered);
    assert!(stats.dropped_frames >= capacity, "{stats:?}");
    assert!(stats.overflow_events >= 1, "{stats:?}");
    assert!(stats.pushed_frames > capacity / 2, "{stats:?}");
    assert!(rig.meters.blocks() > 0);

    // The writer side sees every frame once: audio or silence of the lost length.
    let (audio, silent) = rig.drain();
    assert_eq!(audio, stats.pushed_frames - 8 * BLOCK_FRAMES as u64);
    assert_eq!(silent, stats.dropped_frames);

    // And once the ring has room again the callback is back on the normal path,
    // still without touching the heap.
    let calls = heap_calls_during(|| {
        for _ in 0..16 {
            (rig.callback)(&block);
        }
    });
    assert_eq!(calls, 0);
    assert_eq!(rig.drain(), (16 * BLOCK_FRAMES as u64, 0));
}

#[test]
fn the_output_callback_never_touches_the_heap() {
    const CHANNELS: usize = 64;
    const BLOCK_FRAMES: usize = 512;

    let mut rig = PlaybackRig::new(CHANNELS, 48_000);
    let mut block = vec![0f32; BLOCK_FRAMES * CHANNELS];
    let odd = (BLOCK_FRAMES / 3) * CHANNELS;

    // Warm up: silence before anything is queued, then audio.
    (rig.callback)(&mut block);
    assert!(block.iter().all(|&s| s == 0.0));
    assert_eq!(rig.feed(20 * BLOCK_FRAMES, 0.25), 20 * BLOCK_FRAMES);
    (rig.callback)(&mut block);
    assert!(block.iter().all(|&s| s == 0.25));

    // Steady state, a gain change, odd block sizes and the underrun at the end.
    rig.set_gain(3, 0.0);
    let calls = heap_calls_during(|| {
        for i in 0..40 {
            if i % 7 == 3 {
                (rig.callback)(&mut block[..odd]);
            } else {
                (rig.callback)(&mut block);
            }
        }
    });
    assert_eq!(calls, 0, "the output callback used the heap {calls} times");
    assert_eq!(rig.playhead(), 20 * BLOCK_FRAMES as u64);
    assert!(rig.underruns() >= 1, "the ring ran dry");
    assert!(rig.meters.blocks() >= 42);

    // The muted channel is silent, its neighbours are not.
    assert_eq!(rig.feed(4 * BLOCK_FRAMES, 0.5), 4 * BLOCK_FRAMES);
    (rig.callback)(&mut block);
    assert_eq!(block[3], 0.0);
    assert_eq!(block[2], 0.5);

    // The flush path: queued audio is dropped, silence comes out.
    rig.flush();
    let calls = heap_calls_during(|| {
        for _ in 0..4 {
            (rig.callback)(&mut block);
        }
    });
    assert_eq!(calls, 0);
    assert!(block.iter().all(|&s| s == 0.0));
    // And audio queued after the flush plays from its own start.
    assert_eq!(rig.feed(BLOCK_FRAMES, 0.125), BLOCK_FRAMES);
    let calls = heap_calls_during(|| (rig.callback)(&mut block));
    assert_eq!(calls, 0);
    assert_eq!(block[0], 0.125);
    assert_eq!(rig.playhead(), BLOCK_FRAMES as u64);
}
