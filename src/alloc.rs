//! The memory allocator of the static (musl) build: a small cache per thread in front of
//! musl's `malloc`.
//!
//! musl's allocator keeps memory use low, but every call takes one lock for the whole
//! process: a few requests at the same time (a page and its thumbnails) spend most of
//! their CPU time waiting for each other. Here each thread keeps the small blocks it freed
//! and hands them out again without a lock.
//!
//! Every block still comes from the system allocator, one `malloc` per block with the size
//! of its class. So a block may be freed by any thread (it lands in that thread's cache),
//! and a cache can give blocks back at any time. A block's class follows from the size in
//! its `Layout`, which Rust passes to every call. What a thread keeps is bounded
//! ([`KEEP_PER_CLASS`], [`KEEP_TOTAL`]) and returned when the thread ends.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, UnsafeCell};
use std::ptr;

/// Requests up to this size are cached; larger ones go to the system allocator.
const MAX_SMALL: usize = 4096;
/// Classes are at least this far apart, and every block has this alignment.
const STEP: usize = 16;
/// Block sizes: 16-byte steps up to 128, then four per doubling, so at most a fifth of a
/// block is unused.
const CLASSES: [usize; 28] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024,
    1280, 1536, 1792, 2048, 2560, 3072, 3584, 4096,
];
/// Bytes of one class a thread keeps (but at least [`KEEP_MIN`] blocks).
const KEEP_PER_CLASS: usize = 16 << 10;
const KEEP_MIN: usize = 8;
/// Bytes a thread keeps in all.
const KEEP_TOTAL: usize = 192 << 10;

/// Class index by `(size + 15) / 16`.
const CLASS_OF: [u8; MAX_SMALL / STEP + 1] = {
    let mut table = [0u8; MAX_SMALL / STEP + 1];
    let (mut i, mut class) = (0, 0);
    while i < table.len() {
        if i * STEP > CLASSES[class] {
            class += 1;
        }
        table[i] = class as u8;
        i += 1;
    }
    table
};

/// The class of a request; None when the system allocator serves it directly.
#[inline]
fn class_of(size: usize, align: usize) -> Option<usize> {
    (size <= MAX_SMALL && align <= STEP).then(|| CLASS_OF[size.div_ceil(STEP)] as usize)
}

/// What the system allocator is asked for (and gets back) for a block of a class.
#[inline]
const fn block_layout(class: usize) -> Layout {
    // SAFETY: the alignment is a power of two and the sizes are far below isize::MAX.
    unsafe { Layout::from_size_align_unchecked(CLASSES[class], STEP) }
}

const fn keep(class: usize) -> usize {
    let n = KEEP_PER_CLASS / CLASSES[class];
    if n < KEEP_MIN { KEEP_MIN } else { n }
}

/// A free block: its first bytes point to the next free one of the class.
struct Free {
    next: *mut Free,
}

struct Class {
    head: *mut Free,
    len: usize,
}

struct Cache {
    classes: UnsafeCell<[Class; CLASSES.len()]>,
    bytes: Cell<usize>,
}

impl Cache {
    const fn new() -> Cache {
        Cache {
            classes: UnsafeCell::new(
                [const {
                    Class {
                        head: ptr::null_mut(),
                        len: 0,
                    }
                }; CLASSES.len()],
            ),
            bytes: Cell::new(0),
        }
    }

    /// A kept block of `class`, or null.
    #[inline]
    fn take(&self, class: usize) -> *mut u8 {
        // SAFETY: only the owning thread gets here (thread-local), and nothing below calls
        // back into the cache, so this is the only reference. `head` is null or a block
        // this cache owns, whose first bytes `put` wrote.
        unsafe {
            let c = &mut (&mut *self.classes.get())[class];
            let block = c.head;
            if !block.is_null() {
                c.head = (*block).next;
                c.len -= 1;
                self.bytes.set(self.bytes.get() - CLASSES[class]);
            }
            block.cast()
        }
    }

    /// Keep a freed block of `class`; past the limits, half of the class goes back.
    ///
    /// # Safety
    /// `block` came from the system allocator with `block_layout(class)` and nobody uses it
    /// any more.
    #[inline]
    unsafe fn put(&self, class: usize, block: *mut u8) {
        // SAFETY: as in `take`; the block is at least 16 bytes, aligned to 16, and ours.
        unsafe {
            let c = &mut (&mut *self.classes.get())[class];
            let block: *mut Free = block.cast();
            (*block).next = c.head;
            c.head = block;
            c.len += 1;
            self.bytes.set(self.bytes.get() + CLASSES[class]);
            if c.len > keep(class) || self.bytes.get() > KEEP_TOTAL {
                self.shrink(class, c.len / 2);
            }
        }
    }

    /// Give blocks of `class` back to the system until `left` remain.
    #[cold]
    fn shrink(&self, class: usize, left: usize) {
        // SAFETY: as in `take`; every block of the list came from the system allocator with
        // this layout.
        unsafe {
            let c = &mut (&mut *self.classes.get())[class];
            while c.len > left {
                let block = c.head;
                c.head = (*block).next;
                c.len -= 1;
                self.bytes.set(self.bytes.get() - CLASSES[class]);
                System.dealloc(block.cast(), block_layout(class));
            }
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        for class in 0..CLASSES.len() {
            self.shrink(class, 0);
        }
    }
}

thread_local! {
    static CACHE: Cache = const { Cache::new() };
}

/// See the module docs. Install with `#[global_allocator]`.
pub struct ThreadCached;

// SAFETY: every block handed out comes from `System`, for the caller's layout (large) or for
// its class's layout, whose size and alignment are at least the caller's (small). The class
// depends only on the layout, so `dealloc` and `realloc` find the one `alloc` used. Nothing
// here panics or allocates through the global allocator; `try_with` covers threads whose
// cache is already gone.
unsafe impl GlobalAlloc for ThreadCached {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(class) = class_of(layout.size(), layout.align()) else {
            // SAFETY: the caller's contract.
            return unsafe { System.alloc(layout) };
        };
        let kept = CACHE.try_with(|c| c.take(class)).unwrap_or(ptr::null_mut());
        if !kept.is_null() {
            return kept;
        }
        // SAFETY: the layout has a non-zero size.
        unsafe { System.alloc(block_layout(class)) }
    }

    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        let Some(class) = class_of(layout.size(), layout.align()) else {
            // SAFETY: the caller's contract; `alloc` took the same path.
            return unsafe { System.dealloc(block, layout) };
        };
        // SAFETY: `alloc` got the block with `block_layout(class)`, and the caller is done
        // with it.
        unsafe {
            if CACHE.try_with(|c| c.put(class, block)).is_err() {
                System.dealloc(block, block_layout(class));
            }
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if class_of(layout.size(), layout.align()).is_none() {
            // SAFETY: the caller's contract. Fresh pages are zero already.
            return unsafe { System.alloc_zeroed(layout) };
        }
        // SAFETY: the caller's contract; the block holds at least `layout.size()` bytes.
        unsafe {
            let block = self.alloc(layout);
            if !block.is_null() {
                ptr::write_bytes(block, 0, layout.size());
            }
            block
        }
    }

    #[inline]
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old = class_of(layout.size(), layout.align());
        let new = class_of(new_size, layout.align());
        // SAFETY: the caller's contract; both sizes are valid with this alignment.
        unsafe {
            match (old, new) {
                (None, None) => System.realloc(block, layout, new_size),
                (Some(a), Some(b)) if a == b => block,
                _ => {
                    let moved =
                        self.alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
                    if !moved.is_null() {
                        ptr::copy_nonoverlapping(block, moved, layout.size().min(new_size));
                        self.dealloc(block, layout);
                    }
                    moved
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    #[test]
    fn classes_hold_their_requests() {
        assert!(CLASSES.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(CLASSES[CLASSES.len() - 1], MAX_SMALL);
        for size in 1..=MAX_SMALL {
            let class = class_of(size, 8).unwrap();
            assert!(CLASSES[class] >= size, "{size}");
            // The smallest class that fits.
            assert!(class == 0 || CLASSES[class - 1] < size, "{size}");
        }
        assert_eq!(class_of(MAX_SMALL + 1, 8), None);
        assert_eq!(class_of(64, 64), None);
    }

    #[test]
    fn a_freed_block_is_used_again() {
        let a = ThreadCached;
        // SAFETY: valid layouts; every block is freed once with the layout it was made with.
        unsafe {
            let p = a.alloc(layout(100, 8));
            a.dealloc(p, layout(100, 8));
            // 97 to 112 bytes share a class.
            let q = a.alloc(layout(112, 16));
            assert_eq!(p, q);
            a.dealloc(q, layout(112, 16));
        }
    }

    #[test]
    fn a_cache_stays_within_its_limits() {
        std::thread::spawn(|| {
            let a = ThreadCached;
            // SAFETY: as above.
            unsafe {
                for size in [16usize, 100, 700, 4096] {
                    let blocks: Vec<_> = (0..5000).map(|_| a.alloc(layout(size, 8))).collect();
                    for p in blocks {
                        a.dealloc(p, layout(size, 8));
                    }
                    CACHE.with(|c| {
                        let class = class_of(size, 8).unwrap();
                        let kept = (&*c.classes.get())[class].len;
                        assert!(kept > 0 && kept <= keep(class), "{size}: {kept}");
                        assert!(c.bytes.get() <= KEEP_TOTAL);
                    });
                }
            }
        })
        .join()
        .unwrap();
    }

    /// Blocks keep their contents while they grow, shrink and change owner, zeroed ones
    /// are zero, and alignments hold.
    #[test]
    fn contents_survive_threads_and_reallocs() {
        struct Block(*mut u8, Layout, u8);
        // SAFETY: each block has one owner at a time (it moves through the channel).
        unsafe impl Send for Block {}
        fn check(b: &Block) {
            // SAFETY: the block is alive and `size` bytes long, all of them written.
            let bytes = unsafe { std::slice::from_raw_parts(b.0, b.1.size()) };
            assert!(bytes.iter().all(|x| *x == b.2));
        }
        let (tx, rx) = std::sync::mpsc::channel::<Block>();
        let rx = std::sync::Mutex::new(rx);
        let a = &ThreadCached;
        std::thread::scope(|s| {
            for t in 0..4u64 {
                let tx = tx.clone();
                s.spawn(move || {
                    let mut seed = t + 1;
                    let mut rnd = move |n: u64| {
                        seed = seed
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        (seed >> 33) % n
                    };
                    for i in 0..20_000u64 {
                        let align = 1usize << rnd(8);
                        let l = layout(
                            1 + rnd(if i % 16 == 0 { 40_000 } else { 600 }) as usize,
                            align,
                        );
                        let fill = rnd(255) as u8 + 1;
                        // SAFETY: valid non-zero layouts; sizes tracked with the block.
                        unsafe {
                            let p = if i % 3 == 0 {
                                let p = a.alloc_zeroed(l);
                                assert!(
                                    std::slice::from_raw_parts(p, l.size())
                                        .iter()
                                        .all(|x| *x == 0)
                                );
                                p
                            } else {
                                a.alloc(l)
                            };
                            assert!(!p.is_null() && (p as usize).is_multiple_of(align));
                            p.write_bytes(fill, l.size());
                            let mut b = Block(p, l, fill);
                            if i % 5 == 0 {
                                let n = 1 + rnd(9000) as usize;
                                let p = a.realloc(b.0, b.1, n);
                                assert!(!p.is_null() && (p as usize).is_multiple_of(align));
                                let kept = std::slice::from_raw_parts(p, n.min(b.1.size()));
                                assert!(kept.iter().all(|x| *x == fill));
                                p.write_bytes(fill, n);
                                b = Block(p, layout(n, align), fill);
                            }
                            tx.send(b).unwrap();
                        }
                    }
                });
            }
            drop(tx);
            for _ in 0..3 {
                s.spawn(|| {
                    loop {
                        let next = rx.lock().unwrap().recv();
                        let Ok(b) = next else { break };
                        check(&b);
                        // SAFETY: this thread owns the block now.
                        unsafe { a.dealloc(b.0, b.1) };
                    }
                });
            }
        });
    }
}
