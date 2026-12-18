//! Settings live for the lifetime of the driver's dedicated Rayon pools.
//! Nested parallel iterators always inherit the same policy.
use std::{
    cell::Cell,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Effort {
    Fast,
    #[default]
    Balanced,
    Max,
}

thread_local! {
    static POLICY: Cell<Effort> = const { Cell::new(Effort::Balanced) };
    static TRACE: Cell<bool> = const { Cell::new(false) };
}

impl Effort {
    pub fn current() -> Self {
        POLICY.get()
    }

    pub fn pool(
        self,
        jobs: usize,
        trace: bool,
    ) -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
        rayon::ThreadPoolBuilder::new()
            .num_threads(jobs)
            .start_handler(move |_| {
                POLICY.set(self);
                TRACE.set(trace);
            })
            .build()
    }

    pub(super) fn passes(self) -> usize {
        match self {
            Self::Fast => 0,
            Self::Balanced => 1,
            Self::Max => 2,
        }
    }

    // Bound the total trade across all modes and parses of this block.
    pub(super) fn candidate_limit(self, smallest: usize) -> usize {
        let span = smallest.next_multiple_of(8);
        let extra = match self {
            Self::Fast => span * 3 / 200,
            Self::Balanced => span / 80,
            Self::Max => return smallest,
        };
        span + extra / 8 * 8
    }

    pub(super) fn depth(self) -> usize {
        match self {
            Self::Fast => 32,
            Self::Balanced => 64,
            Self::Max => 128,
        }
    }
}

// Workers accumulate inclusive times. The driver drains the counters at
// each stage boundary, after all jobs have completed.
pub(crate) struct Counter(AtomicU64);

impl Counter {
    #[inline]
    pub fn time(&'static self) -> Option<Timer> {
        TRACE.get().then(|| Timer {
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
    CLUSTER,
    RANS_EMIT,
    BCJ_TRIAL,
    SHUFFLE_TRIAL,
    DICT_TRAIN,
    SHARED_PLAN,
    LOCAL_TRIALS
);
