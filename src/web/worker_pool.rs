use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};

const IO_WORKERS: usize = 12;
const MEDIA_WORKERS: usize = 4;

type Job = Box<dyn FnOnce() + Send + 'static>;

static IO_POOL: OnceLock<BoundedPool> = OnceLock::new();
static MEDIA_POOL: OnceLock<BoundedPool> = OnceLock::new();

pub fn spawn_io<F>(job: F)
where
    F: FnOnce() + Send + 'static,
{
    IO_POOL
        .get_or_init(|| BoundedPool::new("madify-io", IO_WORKERS))
        .execute(job);
}

pub fn spawn_media_io<F>(job: F)
where
    F: FnOnce() + Send + 'static,
{
    MEDIA_POOL
        .get_or_init(|| BoundedPool::new("madify-media", MEDIA_WORKERS))
        .execute(job);
}

struct BoundedPool {
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    workers: Vec<JoinHandle<()>>,
}

impl BoundedPool {
    fn new(name_prefix: &str, count: usize) -> Self {
        let worker_count = count.max(1);
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let rx = Arc::clone(&rx);
            let name = format!("{name_prefix}-{idx}");
            if let Ok(handle) = thread::Builder::new().name(name).spawn(move || {
                worker_loop(&rx);
            }) {
                workers.push(handle);
            }
        }
        Self {
            tx: Mutex::new(Some(tx)),
            workers,
        }
    }

    fn execute<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let boxed: Job = Box::new(job);
        let unsent = {
            let guard = self.tx.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.as_ref() {
                Some(tx) => tx.send(boxed).err().map(|e| e.0),
                None => Some(boxed),
            }
        };
        if let Some(job) = unsent {
            let _ = catch_unwind(AssertUnwindSafe(job));
        }
    }
}

impl Drop for BoundedPool {
    fn drop(&mut self) {
        let _ = self
            .tx
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(rx: &Mutex<mpsc::Receiver<Job>>) {
    loop {
        let job = {
            let guard = rx.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.recv() {
                Ok(job) => job,
                Err(_) => break,
            }
        };
        let _ = catch_unwind(AssertUnwindSafe(job));
    }
    crate::web::os_d2d::shutdown_d2d_tls();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn bounded_pool_executes_concurrent_jobs_within_thread_cap() {
        let caller_id = thread::current().id();
        let completed = Arc::new(AtomicUsize::new(0));
        let valid_names = Arc::new(AtomicUsize::new(0));
        let thread_ids = Arc::new(Mutex::new(HashSet::new()));

        {
            let pool = BoundedPool::new("test-pool", 3);
            for _ in 0..24 {
                let completed = Arc::clone(&completed);
                let valid_names = Arc::clone(&valid_names);
                let thread_ids = Arc::clone(&thread_ids);
                pool.execute(move || {
                    if matches!(thread::current().name(), Some(name) if name.starts_with("test-pool-")) {
                        valid_names.fetch_add(1, Ordering::Relaxed);
                    }
                    thread_ids.lock().unwrap().insert(thread::current().id());
                    thread::sleep(Duration::from_millis(2));
                    completed.fetch_add(1, Ordering::SeqCst);
                });
            }
        }

        assert_eq!(completed.load(Ordering::SeqCst), 24);
        assert_eq!(valid_names.load(Ordering::Relaxed), 24);
        let ids = thread_ids.lock().unwrap();
        assert!(!ids.is_empty());
        assert!(
            ids.len() <= 3,
            "expected at most 3 worker threads, got {}",
            ids.len()
        );
        assert!(!ids.contains(&caller_id));
    }

    #[test]
    fn bounded_pool_survives_job_panic() {
        let (done_tx, done_rx) = mpsc::channel();
        let first_tid = Arc::new(Mutex::new(None));
        let second_tid = Arc::new(Mutex::new(None));

        {
            let pool = BoundedPool::new("test-panic", 1);
            let first_tid_job = Arc::clone(&first_tid);
            pool.execute(move || {
                *first_tid_job.lock().unwrap() = Some(thread::current().id());
                panic!("intentional worker job panic");
            });

            let second_tid_job = Arc::clone(&second_tid);
            pool.execute(move || {
                *second_tid_job.lock().unwrap() = Some(thread::current().id());
                let _ = done_tx.send(42usize);
            });

            let result = done_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("worker thread should survive panic and execute subsequent job");
            assert_eq!(result, 42);
        }

        let tid1 = first_tid
            .lock()
            .unwrap()
            .expect("first job should have started");
        let tid2 = second_tid
            .lock()
            .unwrap()
            .expect("second job should have run");
        assert_eq!(tid1, tid2);
    }
}
