//! Periodic progress heartbeats for long offline preparation steps.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) struct Heartbeat {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Heartbeat {
    pub(crate) fn start(
        phase: &'static str,
        completed: Arc<AtomicUsize>,
        total: Option<usize>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let worker = std::thread::Builder::new()
            .name(format!("{phase} progress"))
            .spawn(move || {
                let began = Instant::now();
                let mut last = 0;
                let mut idle = 0;
                let mut tick = 0usize;
                while !thread_stop.load(Ordering::Relaxed) {
                    thread::park_timeout(Duration::from_secs(4));
                    if thread_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let current = completed.load(Ordering::Relaxed);
                    if current == last {
                        idle += 4;
                    } else {
                        idle = 0;
                        last = current;
                    }
                    let spinner = ["|", "/", "-", "\\"][tick % 4];
                    tick += 1;
                    let count = total.map_or_else(
                        || format!("{current} completed"),
                        |n| format!("{current}/{n}"),
                    );
                    let waiting = if idle == 0 {
                        "items completing".to_owned()
                    } else {
                        format!(
                            "no item completed for {idle}s; one slow compile may still be running"
                        )
                    };
                    println!(
                        "[PRELOAD] {spinner} {phase}: {count}, {:.0}s elapsed; {waiting}",
                        began.elapsed().as_secs_f64()
                    );
                }
            })
            .ok();
        Self { stop, worker }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}
