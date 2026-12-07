//! Helpers for the UI crates' tests.

#![expect(
    clippy::panic,
    reason = "a test helper fails the test that calls it by panicking"
)]

use gpui_kit::{App, Task, TestAppContext};

/// Open a window with `open`, wait until it has, and give back what opening it gave.
///
/// # Panics
///
/// If the window fails to open, or hasn't opened once the test's work has run.
pub fn open_and_wait<T: 'static>(
    cx: &mut TestAppContext,
    open: impl FnOnce(&mut App) -> Task<gpui_kit::Result<T>>,
) -> T {
    let opening = cx.update(open);
    cx.run_until_parked();
    let mut opening = std::pin::pin!(opening);
    let waker = std::task::Waker::noop();
    match opening
        .as_mut()
        .poll(&mut std::task::Context::from_waker(waker))
    {
        std::task::Poll::Ready(Ok(opened)) => opened,
        std::task::Poll::Ready(Err(err)) => panic!("the window didn't open: {err:#}"),
        std::task::Poll::Pending => panic!("the window didn't open"),
    }
}
