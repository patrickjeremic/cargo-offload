use std::sync::{Arc, Mutex, PoisonError};

use super::*;

/// A writer into a buffer that the test keeps.
struct Shared(Arc<Mutex<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_panic_leaves_the_alternate_screen_and_shows_the_cursor() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&written);
    install_restore_hook(move || Shared(Arc::clone(&sink)));

    let result = panic::catch_unwind(|| panic!("drawing failed"));

    assert!(result.is_err());
    let written = written.lock().unwrap_or_else(PoisonError::into_inner);
    // `LeaveAlternateScreen`, then `Show`.
    assert_eq!(written.as_slice(), b"\x1b[?1049l\x1b[?25h");
}
