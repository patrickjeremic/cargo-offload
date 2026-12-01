use std::process::{Child, Command, Stdio};

/// Kills the process group of a shell helper when its test ends.
pub(crate) struct ProcessGroup(u32);

impl ProcessGroup {
    pub(crate) fn new(child: &Child) -> Self {
        Self(child.id())
    }

    /// Keeps the guard from signalling a process group ID that the system
    /// can reuse after the helper and all its children have exited.
    pub(crate) fn disarm(mut self) {
        self.0 = 0;
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if self.0 == 0 {
            return;
        }
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", self.0)])
            .stderr(Stdio::null())
            .status();
    }
}
