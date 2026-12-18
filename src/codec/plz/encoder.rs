use std::{
    cell::Cell,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

thread_local! {
    static TRACE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn pool(
    jobs: usize,
    trace: bool,
) -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(jobs)
        .start_handler(move |_| TRACE.set(trace))
        .build()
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
