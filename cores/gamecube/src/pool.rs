//! Threads that run one job together, for the GX fill (gx.rs): the caller's thread takes part 0,
//! the pool's threads parts 1 to n, and `run` returns once every part is done, so a job may borrow
//! what the caller holds. The threads sleep between jobs and end with the pool.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

type Job = dyn Fn(usize) + Sync;

struct Shared {
    job: AtomicPtr<()>,
    generation: AtomicU64,
    running: AtomicUsize,
    panicked: AtomicBool,
    quit: AtomicBool,
    start_lock: Mutex<()>,
    start: Condvar,
    done_lock: Mutex<()>,
    done: Condvar,
}

impl Shared {
    fn wake(&self) {
        // Pair notification with the worker's predicate check and atomic unlock-and-wait.
        // Without this lock a worker can check the old generation, miss notify_all, then sleep.
        let _lock = self.start_lock.lock().unwrap();
        self.start.notify_all();
    }
}

pub(crate) struct Pool {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Pool {
    /// A pool of `threads` threads besides the caller's.
    pub(crate) fn new(threads: usize) -> Pool {
        let shared = Arc::new(Shared {
            job: AtomicPtr::new(std::ptr::null_mut()),
            generation: AtomicU64::new(0),
            running: AtomicUsize::new(0),
            panicked: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            start_lock: Mutex::new(()),
            start: Condvar::new(),
            done_lock: Mutex::new(()),
            done: Condvar::new(),
        });
        let threads = (1..=threads)
            .map(|part| {
                let shared = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name(format!("gx-fill-{part}"))
                    .spawn(move || work(&shared, part))
                    .expect("GX fill thread")
            })
            .collect();
        Pool { shared, threads }
    }

    /// Parts a job is run in: the pool's threads and the caller's.
    pub(crate) fn parts(&self) -> usize {
        self.threads.len() + 1
    }

    /// Runs `job(part)` for every part, part 0 on this thread, and returns when all are done.
    pub(crate) fn run<'a>(&self, job: &'a (dyn Fn(usize) + Sync + 'a)) {
        let job_ref: &(dyn Fn(usize) + Sync + 'a) = job;
        // SAFETY: `run` does not return until all worker threads finish (running decrements to 0),
        // so `job_ref` on the caller's stack outlives all worker accesses.
        let job_ptr = (&job_ref as *const &(dyn Fn(usize) + Sync + 'a)) as *mut ();
        self.shared.job.store(job_ptr, Ordering::Release);
        self.shared.running.store(self.threads.len(), Ordering::Release);
        self.shared.generation.fetch_add(1, Ordering::Release);

        self.shared.wake();
        let mine = catch_unwind(AssertUnwindSafe(|| job(0)));

        let mut spin = 0;
        while spin < 4000 {
            if self.shared.running.load(Ordering::Acquire) == 0 {
                break;
            }
            std::hint::spin_loop();
            spin += 1;
        }

        if self.shared.running.load(Ordering::Acquire) > 0 {
            let mut lock = self.shared.done_lock.lock().unwrap();
            while self.shared.running.load(Ordering::Acquire) > 0 {
                lock = self.shared.done.wait(lock).unwrap();
            }
        }

        self.shared.job.store(std::ptr::null_mut(), Ordering::Release);
        let panicked = self.shared.panicked.swap(false, Ordering::AcqRel);
        if let Err(payload) = mine {
            resume_unwind(payload);
        }
        assert!(!panicked, "a GX fill thread panicked");
    }
}

fn work(shared: &Shared, part: usize) {
    let mut seen = 0;
    loop {
        let mut spin = 0;
        while spin < 2000 {
            if shared.generation.load(Ordering::Acquire) != seen || shared.quit.load(Ordering::Relaxed) {
                break;
            }
            std::hint::spin_loop();
            spin += 1;
        }

        if shared.generation.load(Ordering::Acquire) == seen && !shared.quit.load(Ordering::Relaxed) {
            let mut lock = shared.start_lock.lock().unwrap();
            while shared.generation.load(Ordering::Acquire) == seen && !shared.quit.load(Ordering::Relaxed) {
                lock = shared.start.wait(lock).unwrap();
            }
        }

        if shared.quit.load(Ordering::Relaxed) {
            return;
        }

        seen = shared.generation.load(Ordering::Acquire);
        let job_ptr = shared.job.load(Ordering::Acquire);
        assert!(!job_ptr.is_null(), "a job for a new generation");
        let job: &Job = unsafe { *(job_ptr as *const &Job) };

        let finished = catch_unwind(AssertUnwindSafe(|| job(part))).is_ok();
        if !finished {
            shared.panicked.store(true, Ordering::Release);
        }
        let remaining = shared.running.fetch_sub(1, Ordering::AcqRel) - 1;
        if remaining == 0 {
            let _lock = shared.done_lock.lock().unwrap();
            shared.done.notify_one();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Release);
        self.shared.generation.fetch_add(1, Ordering::Release);
        self.shared.wake();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Pool;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    /// Every part runs once a job, jobs after jobs, borrowing the caller's data.
    #[test]
    fn each_part_runs_once_per_job() {
        let pool = Pool::new(3);
        for round in 1..=100u64 {
            let sums: Vec<AtomicU64> = (0..pool.parts()).map(|_| AtomicU64::new(0)).collect();
            pool.run(&|part| {
                sums[part].fetch_add(round * (part as u64 + 1), Ordering::Relaxed);
            });
            for (part, sum) in sums.iter().enumerate() {
                assert_eq!(sum.load(Ordering::Relaxed), round * (part as u64 + 1));
            }
        }
    }

    #[test]
    fn sleeping_workers_receive_jobs_and_the_pool_can_be_dropped() {
        let pool = Pool::new(3);
        for _ in 0..100 {
            // Let the workers exhaust their spin and enter the condvar wait between jobs.
            std::thread::sleep(Duration::from_millis(1));
            let calls = AtomicU64::new(0);
            pool.run(&|_| { calls.fetch_add(1, Ordering::Relaxed); });
            assert_eq!(calls.load(Ordering::Relaxed), 4);
        }
        std::thread::sleep(Duration::from_millis(1));
        drop(pool);
    }

    #[test]
    fn a_panic_waits_for_borrowed_jobs_and_allows_reuse() {
        for panicking_part in [0, 1] {
            let pool = Pool::new(3);
            let done = AtomicU64::new(0);
            let result = catch_unwind(AssertUnwindSafe(|| pool.run(&|part| {
                if part == panicking_part { panic!("test job"); }
                std::thread::sleep(Duration::from_millis(2));
                done.fetch_add(1, Ordering::Relaxed);
            })));
            assert!(result.is_err());
            assert_eq!(done.load(Ordering::Relaxed), 3, "borrowed jobs must finish before run unwinds");
            pool.run(&|_| { done.fetch_add(1, Ordering::Relaxed); });
            assert_eq!(done.load(Ordering::Relaxed), 7);
        }
    }
}
