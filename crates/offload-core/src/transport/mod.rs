//! The transport of one call (`docs/transport.md`): the `ssh` options, the
//! remote script and its bootstrap, the quoting of its arguments, the
//! status line that the script answers with, and the plain output for a
//! local stream that is no terminal. The housekeeping of the remote state
//! folder runs through the same scripts.

mod doctor_probe;
mod housekeeping;
mod plain_output;
mod remote_script;
mod shell_word;
mod ssh_options;
mod status;

pub use doctor_probe::{
    AgentKeys, DiskSpace, DoctorProbe, HostFacts, HostLoader, ProbeError, RemoteTool, ToolState,
};
pub use housekeeping::{GcRun, HostClock, Housekeeping};
pub use plain_output::PlainOutput;
pub use remote_script::{
    BOOTSTRAP_COMMAND, CargoBuildEnv, CargoBuildEnvError, ProgressWidth, RemoteScript,
    ScriptBuilder, ScriptCleanup, ScriptCommand, ScriptStep,
};
pub(crate) use remote_script::{lock_exec_step, lock_holds_file, lock_step, push_command_line};
pub use shell_word::{QuoteError, ShellWord};
pub use ssh_options::{
    ControlDir, ControlDirError, ControlDirProblem, RSYNC_SHELL, RSYNC_SHELL_HOST,
    RSYNC_SHELL_OPTIONS, SshCall, SshOptions,
};
pub use status::{Repair, Status, StatusError};
