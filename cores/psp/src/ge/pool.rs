//! A pool of threads for the GE's row bands. A sprite or a batch of triangles of a few thousand pixels
//! is worth the cores only if handing it over costs little: starting and joining three threads takes
//! about 90 microseconds on a Pi 5, waking three parked ones about 5, and a 2D menu is tens of thousands
//! of such draws. The caller works the first band itself, as it did with scoped threads.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

/// A job: a function of the band number, borrowed from the caller for the length of `run`.
struct Job(*const (dyn Fn(usize) + Sync));

// The pointer is only used between `run` publishing it and every taker having finished, while `run`
// holds the borrow it came from.
unsafe impl Send for Job {}

struct State {
    /// Counts the jobs handed out; a worker sleeps until it differs from the last it saw.
    generation: u64,
    job: Option<Job>,
    /// How many bands the current job has, the caller's included: workers 1.. below it take part.
    bands: usize,
    /// The takers that have not finished the current job.
    pending: usize,
    panicked: bool,
    quit: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    done: Condvar,
}

pub struct Pool {
    shared: Arc<Shared>,
    /// Threads besides the caller's.
    workers: usize,
    /// Held while a job runs: one at a time.
    submit: Mutex<Vec<JoinHandle<()>>>,
}

impl Pool {
    /// A pool with `workers` threads besides the caller's, started the first time a job needs them.
    pub fn new(workers: usize) -> Pool {
        Pool {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    generation: 0,
                    job: None,
                    bands: 0,
                    pending: 0,
                    panicked: false,
                    quit: false,
                }),
                wake: Condvar::new(),
                done: Condvar::new(),
            }),
            workers,
            submit: Mutex::new(Vec::new()),
        }
    }

    /// Runs `f(0)` here and `f(1)` to `f(bands - 1)` on the workers, returning when all are done. More
    /// bands than the pool has threads run one after the other here. A panic in any band is raised here
    /// once every band has finished.
    pub fn run(&self, bands: usize, f: &(dyn Fn(usize) + Sync)) {
        if bands <= 1 || self.workers == 0 {
            for band in 0..bands {
                f(band);
            }
            return;
        }
        if bands > self.workers + 1 {
            for band in 0..bands {
                f(band);
            }
            return;
        }
        let mut handles = self.submit.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if handles.is_empty() {
            for index in 1..=self.workers {
                let shared = self.shared.clone();
                handles.push(
                    std::thread::Builder::new()
                        .name(format!("ge-band-{index}"))
                        .spawn(move || worker(shared, index))
                        .expect("a GE band thread starts"),
                );
            }
        }
        // Safety: `job` is read by the workers only from here until `pending` reaches zero, and this
        // function does not return (a panic of its own band included) before that.
        let job: *const (dyn Fn(usize) + Sync) = f;
        let job: *const (dyn Fn(usize) + Sync + 'static) = unsafe { std::mem::transmute(job) };
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.job = Some(Job(job));
            state.bands = bands;
            state.pending = bands - 1;
            state.panicked = false;
            state.generation += 1;
            self.shared.wake.notify_all();
        }
        let own = catch_unwind(AssertUnwindSafe(|| f(0)));
        let panicked = {
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            while state.pending > 0 {
                state = self.shared.done.wait(state).unwrap_or_else(|p| p.into_inner());
            }
            state.job = None;
            state.panicked
        };
        drop(handles);
        if let Err(payload) = own {
            resume_unwind(payload);
        }
        assert!(!panicked, "a GE band worker panicked");
    }

    /// `f(0)` to `f(bands - 1)` run as `run` does, their results in order.
    pub fn map<T: Send>(&self, bands: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
        let slots: Vec<Mutex<Option<T>>> = (0..bands).map(|_| Mutex::new(None)).collect();
        self.run(bands, &|band| {
            let value = f(band);
            *slots[band].lock().unwrap_or_else(|p| p.into_inner()) = Some(value);
        });
        slots
            .into_iter()
            .map(|slot| slot.into_inner().unwrap_or_else(|p| p.into_inner()).expect("every band ran"))
            .collect()
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let handles = std::mem::take(&mut *self.submit.lock().unwrap_or_else(|p| p.into_inner()));
        if handles.is_empty() {
            return;
        }
        self.shared.state.lock().unwrap_or_else(|p| p.into_inner()).quit = true;
        self.shared.wake.notify_all();
        for handle in handles {
            let _ = handle.join();
        }
    }
}

fn worker(shared: Arc<Shared>, index: usize) {
    let mut seen = 0;
    loop {
        let job = {
            let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
            while state.generation == seen && !state.quit {
                state = shared.wake.wait(state).unwrap_or_else(|p| p.into_inner());
            }
            if state.quit {
                return;
            }
            seen = state.generation;
            if index >= state.bands {
                continue;
            }
            state.job.as_ref().map(|job| job.0)
        };
        let Some(job) = job else { continue };
        // Safety: see `Pool::run`.
        let result = catch_unwind(AssertUnwindSafe(|| unsafe { (*job)(index) }));
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        if result.is_err() {
            state.panicked = true;
        }
        state.pending -= 1;
        if state.pending == 0 {
            shared.done.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn every_band_runs_once_and_results_come_back_in_order() {
        let pool = Pool::new(3);
        for round in 0..200 {
            let seen = AtomicUsize::new(0);
            let results = pool.map(4, |band| {
                seen.fetch_add(1 << band, Ordering::SeqCst);
                band * 10 + round
            });
            assert_eq!(results, [round, 10 + round, 20 + round, 30 + round]);
            assert_eq!(seen.load(Ordering::SeqCst), 0b1111);
        }
    }

    #[test]
    fn fewer_bands_than_workers_and_more_than_the_pool_has_still_run_whole() {
        let pool = Pool::new(2);
        assert_eq!(pool.map(1, |band| band), [0]);
        assert_eq!(pool.map(2, |band| band), [0, 1]);
        assert_eq!(pool.map(3, |band| band), [0, 1, 2]);
        assert_eq!(pool.map(5, |band| band), [0, 1, 2, 3, 4], "five bands on three threads");
        assert_eq!(Pool::new(0).map(3, |band| band), [0, 1, 2]);
    }

    #[test]
    fn bands_borrow_the_callers_data() {
        let pool = Pool::new(3);
        let mut data = vec![0u32; 4096];
        let chunk = data.len() / 4;
        let pointer = data.as_mut_ptr() as usize;
        pool.run(4, &|band| {
            // Each band owns a quarter of `data`.
            let part = unsafe { std::slice::from_raw_parts_mut((pointer as *mut u32).add(band * chunk), chunk) };
            part.iter_mut().for_each(|value| *value = band as u32 + 1);
        });
        assert!(data.chunks(chunk).enumerate().all(|(band, part)| part.iter().all(|&v| v == band as u32 + 1)));
    }

    #[test]
    fn a_panic_in_a_band_is_raised_after_every_band_has_finished() {
        let pool = Pool::new(3);
        let finished = AtomicUsize::new(0);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            pool.run(4, &|band| {
                if band == 2 {
                    panic!("band two fails");
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                finished.fetch_add(1, Ordering::SeqCst);
            });
        }));
        assert!(outcome.is_err());
        assert_eq!(finished.load(Ordering::SeqCst), 3, "the others ran to the end first");
        // The pool is usable afterwards.
        assert_eq!(pool.map(4, |band| band), [0, 1, 2, 3]);
    }
}
