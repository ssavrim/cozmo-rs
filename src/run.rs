//! Signal-aware application helpers; the executable installs the Ctrl-C handler.
use std::sync::atomic::{AtomicBool, Ordering};
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
pub fn request_shutdown() {
    SHUTDOWN.store(true, Ordering::SeqCst);
}
pub fn shutdown_requested() -> bool {
    SHUTDOWN.load(Ordering::SeqCst)
}
pub fn with_robot<T>(
    address: impl std::net::ToSocketAddrs,
    f: impl FnOnce(&mut crate::Client) -> crate::Result<T>,
) -> crate::Result<T> {
    let mut client = crate::Client::connect(address, std::time::Duration::from_secs(5))?;
    let result = f(&mut client);
    let disconnected = client.disconnect();
    match result {
        Err(e) => Err(e),
        Ok(value) => {
            disconnected?;
            Ok(value)
        }
    }
}
