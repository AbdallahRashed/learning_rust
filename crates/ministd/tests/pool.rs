//! Thread pool tests (also run under Miri, except the timing test).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ministd::pool::ThreadPool;

#[test]
fn drop_runs_every_queued_job_then_joins() {
    static DONE: AtomicUsize = AtomicUsize::new(0);
    let jobs = if cfg!(miri) { 20 } else { 1000 };
    {
        let pool = ThreadPool::new(4);
        for _ in 0..jobs {
            pool.execute(|| {
                DONE.fetch_add(1, Ordering::Relaxed);
            });
        }
    } // graceful shutdown: close the channel, drain, join
    assert_eq!(DONE.load(Ordering::Relaxed), jobs);
}

#[test]
fn spawn_returns_results() {
    let pool = ThreadPool::new(3);
    let handles: Vec<_> = (0..10u64).map(|i| pool.spawn(move || i * i)).collect();
    let squares: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(squares, (0..10).map(|i| i * i).collect::<Vec<_>>());
}

#[test]
#[cfg_attr(miri, ignore = "wall-clock timing")]
fn jobs_run_in_parallel() {
    // If a worker held the receiver lock while running its job, these
    // would run one at a time: 4 × 100 ms = 400 ms.
    let pool = ThreadPool::new(4);
    let start = Instant::now();
    let handles: Vec<_> = (0..4)
        .map(|_| pool.spawn(|| std::thread::sleep(Duration::from_millis(100))))
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(300),
        "took {elapsed:?}: jobs were serialised"
    );
}

#[test]
fn a_panicking_job_does_not_kill_its_worker() {
    let pool = ThreadPool::new(1); // one worker: it must survive the panic
    let failed = pool.spawn(|| -> u8 { panic!("job exploded") }).join();
    assert_eq!(failed.unwrap_err().0, "job exploded");
    assert_eq!(
        pool.spawn(|| 7).join().unwrap(),
        7,
        "the same worker keeps going"
    );
}

#[test]
fn scoped_jobs_borrow_and_mutate_local_data() {
    let pool = ThreadPool::new(4);
    let mut data: Vec<u64> = (1..=100).collect();
    let total = AtomicUsize::new(0); // borrowed, not Arc'd
    pool.scope(|s| {
        for chunk in data.chunks_mut(10) {
            let total = &total;
            s.spawn(move || {
                for x in chunk.iter_mut() {
                    *x *= 2;
                }
                total.fetch_add(chunk.iter().sum::<u64>() as usize, Ordering::Relaxed);
            });
        }
    }); // every job has finished here: the borrows end
    assert_eq!(total.into_inner(), 2 * 5050);
    assert_eq!(data[99], 200);
}

#[test]
fn scope_waits_for_jobs_even_when_its_closure_panics() {
    let pool = ThreadPool::new(2);
    let finished = AtomicUsize::new(0);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pool.scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(if cfg!(miri) { 1 } else { 50 }));
                finished.fetch_add(1, Ordering::SeqCst); // `finished` must still exist
            });
            panic!("scope body fails after spawning");
        })
    }));
    assert!(result.is_err());
    assert_eq!(
        finished.load(Ordering::SeqCst),
        1,
        "the job completed before scope returned"
    );
}

#[test]
fn a_panicking_scoped_job_is_reported() {
    let pool = ThreadPool::new(2);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pool.scope(|s| s.spawn(|| panic!("inner")));
    }));
    assert!(result.is_err());
    assert_eq!(
        pool.spawn(|| "still usable").join().unwrap(),
        "still usable"
    );
}
