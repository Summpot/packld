use rayon::{ThreadPool, ThreadPoolBuilder, prelude::*};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};

static TRACE_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// Shared by every level of a link, from input files down to blocks.
pub(crate) struct Pool {
    jobs: usize,
    workers: OnceLock<Option<ThreadPool>>,
    trace: bool,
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
        jobs,
        workers: OnceLock::new(),
        trace,
    }
}

impl Pool {
    // Defer startup until work can split. A single input may still contain
    // many members or blocks. If pool creation fails, use the same serial
    // path as PACKLD_JOBS=1, without touching Rayon's global pool.
    fn workers(&self) -> Option<&ThreadPool> {
        if self.jobs <= 1 {
            return None;
        }
        self.workers
            .get_or_init(|| ThreadPoolBuilder::new().num_threads(self.jobs).build().ok())
            .as_ref()
    }

    pub(crate) fn join<A: Send, B: Send>(
        &self,
        left: impl FnOnce() -> A + Send,
        right: impl FnOnce() -> B + Send,
    ) -> (A, B) {
        match self.workers() {
            Some(workers) => workers.install(|| rayon::join(left, right)),
            None => (left(), right()),
        }
    }

    // Indexed parallel iterators preserve input order when collecting.
    pub(crate) fn map<'a, T: Sync, R: Send>(
        &self,
        items: &'a [T],
        f: impl Fn(&'a T) -> R + Sync + Send,
    ) -> Vec<R> {
        if items.len() > 1
            && let Some(workers) = self.workers()
        {
            workers.install(|| items.par_iter().map(f).collect())
        } else {
            items.iter().map(f).collect()
        }
    }

    pub(crate) fn map_chunks<'a, T: Sync, R: Send>(
        &self,
        data: &'a [T],
        chunk_size: usize,
        f: impl Fn(&'a [T]) -> R + Sync + Send,
    ) -> Vec<R> {
        if data.len() > chunk_size
            && let Some(workers) = self.workers()
        {
            workers.install(|| data.par_chunks(chunk_size).map(f).collect())
        } else {
            data.chunks(chunk_size).map(f).collect()
        }
    }
}

#[test]
fn nested_maps_share_one_budget_and_keep_input_order() {
    use std::thread;

    let rows = [0, 3, 5, 37, 1, 21, 100, 8, 41];
    let caller = thread::current().id();
    for jobs in [1, 2, 4, 8] {
        let pool = pool(jobs, false);
        let check_worker = || {
            if jobs == 1 {
                assert_eq!(thread::current().id(), caller);
            } else {
                let workers = pool.workers.get().unwrap().as_ref().unwrap();
                assert!(workers.current_thread_index().is_some());
                assert_eq!(rayon::current_num_threads(), jobs);
            }
        };
        let values = pool.map(&rows, |&n| {
            let items = (0..n).collect::<Vec<_>>();
            pool.map_chunks(&items, 1, |item| {
                pool.join(
                    || {
                        check_worker();
                        n
                    },
                    || {
                        check_worker();
                        item[0]
                    },
                )
            })
        });
        for (row, n) in values.iter().zip(rows) {
            assert!(row.iter().copied().eq((0..n).map(|i| (n, i))));
        }
        assert_eq!(pool.workers.get().is_none(), jobs == 1);
    }
}

#[test]
fn a_single_input_can_split_lazily() {
    let pool = pool(2, false);
    let values = pool.map(&[1], |&x| {
        assert!(pool.workers.get().is_none());
        pool.map(&[2, 3], |&y| x + y)
    });
    assert_eq!(values, [[3, 4]]);
    assert!(pool.workers.get().is_some());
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
