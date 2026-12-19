use std::{
    num::NonZero,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::{Duration, Instant},
};

pub(crate) use chili::Scope;

static TRACE_DEPTH: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct Pool {
    pool: chili::ThreadPool,
    trace: bool,
}

impl Pool {
    pub fn scope(&self) -> Scope<'_> {
        self.pool.scope()
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        if self.trace {
            TRACE_DEPTH.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub(crate) fn pool(jobs: usize, trace: bool) -> Pool {
    if trace {
        TRACE_DEPTH.fetch_add(1, Ordering::Relaxed);
    }
    Pool {
        pool: chili::ThreadPool::with_config(chili::Config {
            thread_count: NonZero::new(jobs.max(1)),
            heartbeat_interval: Duration::from_micros(100),
        }),
        trace,
    }
}

/// Map `items` in parallel while preserving input order. Triggering a
/// heartbeat before running a leaf shares queued work immediately on
/// coarse-grained compression blocks instead of waiting for the first leaf.
pub(crate) fn par_map<'a, T: Sync, R: Send>(
    scope: &mut Scope<'_>,
    items: &'a [T],
    f: &(impl Fn(&mut Scope<'_>, &'a T) -> R + Sync),
) -> Vec<R> {
    fn run<'a, T: Sync, R: Send>(
        scope: &mut Scope<'_>,
        items: &'a [T],
        out: &mut [Option<R>],
        f: &(impl Fn(&mut Scope<'_>, &'a T) -> R + Sync),
    ) {
        if items.is_empty() {
            return;
        }
        if items.len() == 1 {
            scope.join_with_heartbeat_every::<1, _, _, _, _>(
                |s| out[0] = Some(f(s, &items[0])),
                |_| (),
            );
            return;
        }
        let mid = items.len() / 2;
        let (li, ri) = items.split_at(mid);
        let (lo, ro) = out.split_at_mut(mid);
        scope.join_with_heartbeat_every::<1, _, _, _, _>(
            |s| run(s, li, lo, f),
            |s| run(s, ri, ro, f),
        );
    }
    let mut out = Vec::with_capacity(items.len());
    out.resize_with(items.len(), || None);
    run(scope, items, &mut out, f);
    out.into_iter().map(Option::unwrap).collect()
}

#[allow(dead_code)]
pub(crate) fn par_chunks_map<'a, T: Sync, R: Send>(
    scope: &mut Scope<'_>,
    data: &'a [T],
    chunk_size: usize,
    f: &(impl Fn(&'a [T]) -> R + Sync),
) -> Vec<R> {
    if data.is_empty() {
        return Vec::new();
    }
    let count = data.len().div_ceil(chunk_size);
    let mut out = Vec::with_capacity(count);
    out.resize_with(count, || None);
    fn run<'a, T: Sync, R: Send>(
        scope: &mut Scope<'_>,
        data: &'a [T],
        chunk_size: usize,
        out: &mut [Option<R>],
        f: &(impl Fn(&'a [T]) -> R + Sync),
    ) {
        if out.len() == 1 {
            scope.join_with_heartbeat_every::<1, _, _, _, _>(|_| out[0] = Some(f(data)), |_| ());
            return;
        }
        let mid_chunks = out.len() / 2;
        let mid_bytes = mid_chunks * chunk_size;
        let (ld, rd) = data.split_at(mid_bytes);
        let (lo, ro) = out.split_at_mut(mid_chunks);
        scope.join_with_heartbeat_every::<1, _, _, _, _>(
            |s| run(s, ld, chunk_size, lo, f),
            |s| run(s, rd, chunk_size, ro, f),
        );
    }
    run(scope, data, chunk_size, &mut out, f);
    out.into_iter().map(Option::unwrap).collect()
}

// Workers accumulate inclusive times. The driver drains the counters at
// each stage boundary, after all jobs have completed.
pub(crate) struct Counter(AtomicU64);

impl Counter {
    #[inline]
    pub fn time(&'static self) -> Option<Timer> {
        (TRACE_DEPTH.load(Ordering::Relaxed) != 0).then(|| Timer {
            counter: &self.0,
            start: Instant::now(),
        })
    }
}

pub(crate) struct Timer {
    counter: &'static AtomicU64,
    start: Instant,
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.counter
            .fetch_add(self.start.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

macro_rules! counters {
    ($($name:ident),*) => {
        $(pub(crate) static $name: Counter = Counter(AtomicU64::new(0));)*
        pub(crate) fn timings() -> String {
            use std::fmt::Write;
            let mut out = String::new();
            $(
                let ms = $name.0.swap(0, Ordering::Relaxed) as f64 / 1e6;
                write!(out, " {}_ms={ms:.3}", stringify!($name).to_ascii_lowercase()).unwrap();
            )*
            out
        }
    };
}

counters!(
    FINDER,
    INITIAL_PARSE,
    REPARSE,
    RANS_EMIT,
    BCJ_TRIAL,
    SHUFFLE_TRIAL
);
