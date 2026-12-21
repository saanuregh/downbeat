//! The end-to-end tests' product binary: downbeat's command line over the product in this crate.

fn main() -> std::process::ExitCode {
    // For the test of the ready limit: a child process that never says it is ready.
    if std::env::var_os("E2E_CHILD_STALLS").is_some() && std::env::var_os("DOWNBEAT_CHILD_FD").is_some() {
        loop {
            std::thread::park();
        }
    }
    // For the test of a cancel during a child's start: a child that takes this long to be ready.
    if let Some(millis) = std::env::var("E2E_CHILD_STARTS_SLOWLY_MS").ok().and_then(|millis| millis.parse().ok())
        && std::env::var_os("DOWNBEAT_CHILD_FD").is_some()
    {
        std::thread::sleep(std::time::Duration::from_millis(millis));
    }
    // For the measurement of the schedules list: how many schedules `on_many_schedules` gets.
    if let Some(count) = std::env::var("E2E_MEASURED_SCHEDULES").ok().and_then(|count| count.parse().ok()) {
        downbeat_e2e::measured::MEASURED_SCHEDULES.store(count, std::sync::atomic::Ordering::Relaxed);
    }
    // For the measurement of the calendar: how many every-second schedules `on_many_schedules` gets.
    if let Some(count) = std::env::var("E2E_MEASURED_EVERY_SECOND").ok().and_then(|count| count.parse().ok()) {
        downbeat_e2e::measured::MEASURED_EVERY_SECOND.store(count, std::sync::atomic::Ordering::Relaxed);
    }
    // For the tests and measurements of a product with no `on_event`.
    if std::env::var_os(downbeat_e2e::WITHOUT_ON_EVENT).is_some() {
        return downbeat::run(downbeat_e2e::definition_without_callbacks);
    }
    downbeat::run(downbeat_e2e::definition)
}
