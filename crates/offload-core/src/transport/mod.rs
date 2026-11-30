//! The transport of one call (`docs/transport.md`): the `ssh` options, the
//! remote script and its bootstrap, the quoting of its arguments, and the
//! status line that the script answers with.

mod remote_script;
mod shell_word;
mod ssh_options;
mod status;

pub use remote_script::{
    BOOTSTRAP_COMMAND, RemoteScript, ScriptBuilder, ScriptCleanup, ScriptCommand, ScriptStep,
    TerminalStyle,
};
pub(crate) use remote_script::{lock_exec_step, lock_step, push_command_line};
pub use shell_word::{QuoteError, ShellWord};
pub use ssh_options::{
    ControlDir, ControlDirError, ControlDirProblem, RSYNC_SHELL, RSYNC_SHELL_HOST,
    RSYNC_SHELL_OPTIONS, SshCall, SshOptions,
};
pub use status::{Repair, Status, StatusError};
