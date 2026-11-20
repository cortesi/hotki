//! Minimal test support utilities for `hotki-world` consumers.

use std::future::Future;

use parking_lot::Mutex;
use tokio::runtime::Builder;

static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Run an async test body on a dedicated current-thread Tokio runtime and shut
/// it down promptly.
pub fn run_async_test<F>(fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    run_async_test_with_time(fut, false);
}

/// Run an async test body on a dedicated current-thread runtime with Tokio time
/// paused.
pub fn run_async_test_paused<F>(fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    run_async_test_with_time(fut, true);
}

fn run_async_test_with_time<F>(fut: F, start_paused: bool)
where
    F: Future<Output = ()> + Send + 'static,
{
    let _guard = TEST_LOCK.lock();
    struct RuntimeGuard(Option<tokio::runtime::Runtime>);

    impl Drop for RuntimeGuard {
        fn drop(&mut self) {
            if let Some(rt) = self.0.take() {
                rt.shutdown_background();
            }
        }
    }

    let mut builder = Builder::new_current_thread();
    builder.enable_all();
    builder.start_paused(start_paused);
    let rt = builder.build().expect("build test runtime");
    let guard = RuntimeGuard(Some(rt));
    guard
        .0
        .as_ref()
        .expect("runtime guard always holds runtime until drop")
        .block_on(fut);
    // RuntimeGuard drops here, enforcing an eager shutdown of the runtime.
}
