//! Local folders of the client: the state folder with the client ID and
//! the state files, and the runtime folder with the SSH control sockets
//! and the call states of the dashboard.

use std::{
    env,
    error::Error,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process,
};

use offload_core::{ClientId, ControlDir, ControlDirError};

const APP_DIR: &str = "cargo-offload";
const CLIENT_ID_FILE: &str = "client-id-v1";

/// Folder of the local state: `$XDG_STATE_HOME/cargo-offload/`, else
/// `$HOME/.local/state/cargo-offload/`.
///
/// The XDG base directory specification ignores an empty or relative value.
pub fn state_dir(
    xdg_state_home: Option<OsString>,
    home: Option<OsString>,
) -> Result<PathBuf, LocalStateError> {
    if let Some(base) = absolute(xdg_state_home) {
        return Ok(base.join(APP_DIR));
    }
    let home = absolute(home).ok_or(LocalStateError::NoHome)?;
    Ok(home.join(".local/state").join(APP_DIR))
}

/// Folder of the control sockets: `$XDG_RUNTIME_DIR/cargo-offload/`, else
/// `cargo-offload-<uid>` in the temporary folder.
pub fn control_dir_path(xdg_runtime_dir: Option<OsString>, temp_dir: &Path, uid: u32) -> PathBuf {
    match absolute(xdg_runtime_dir) {
        Some(base) => base.join(APP_DIR),
        None => temp_dir.join(format!("{APP_DIR}-{uid}")),
    }
}

fn absolute(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// The runtime folder of the current user, from `XDG_RUNTIME_DIR` or the
/// temporary folder, prepared with [`prepare_control_dir`]: the folder of
/// the SSH control sockets and of the call state files of the dashboard.
pub fn runtime_dir() -> Result<(PathBuf, ControlDir), LocalStateError> {
    let uid = rustix::process::getuid().as_raw();
    let path = control_dir_path(env::var_os("XDG_RUNTIME_DIR"), &env::temp_dir(), uid);
    let control_dir = prepare_control_dir(&path, uid)?;
    Ok((path, control_dir))
}

/// Checks the control socket folder, then creates it with mode `0700`.
///
/// The fallback folder lives in the shared temporary folder, where another
/// user can create the name first. A socket there would give that user the
/// SSH connection. So the folder must be a real folder of `uid` that no
/// other user can enter.
pub fn prepare_control_dir(path: &Path, uid: u32) -> Result<ControlDir, LocalStateError> {
    let control_dir = ControlDir::new(path).map_err(LocalStateError::ControlDir)?;
    let io_error = |source| LocalStateError::Io {
        action: "create the SSH control socket folder",
        path: path.to_path_buf(),
        source,
    };
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(io_error(error)),
    }
    let metadata = fs::symlink_metadata(path).map_err(io_error)?;
    let private =
        metadata.is_dir() && metadata.uid() == uid && metadata.permissions().mode() & 0o077 == 0;
    if !private {
        return Err(LocalStateError::NotPrivate(path.to_path_buf()));
    }
    Ok(control_dir)
}

/// Reads the client ID from `state_dir`, or creates it on the first run
/// from 16 bytes of `/dev/urandom`.
pub fn load_or_create_client_id(state_dir: &Path) -> Result<ClientId, LocalStateError> {
    load_or_create_with(state_dir, random_bytes)
}

/// `N` bytes of `/dev/urandom`.
pub fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Two first runs can race. Each writes its candidate to its own temporary
/// file and publishes it with `link(2)`, which never replaces an existing
/// file. The loser removes its candidate and reads the winner's ID, so only
/// one ID is ever used.
fn load_or_create_with(
    state_dir: &Path,
    random: impl FnOnce() -> io::Result<[u8; ClientId::LEN]>,
) -> Result<ClientId, LocalStateError> {
    let path = state_dir.join(CLIENT_ID_FILE);
    let io_error = |action, path: &Path| {
        let path = path.to_path_buf();
        move |source| LocalStateError::Io {
            action,
            path,
            source,
        }
    };
    match read_client_id(&path) {
        Err(LocalStateError::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {}
        other => return other,
    }

    fs::create_dir_all(state_dir).map_err(io_error("create the state folder", state_dir))?;
    let candidate = random().map_err(io_error("read random bytes", Path::new("/dev/urandom")))?;
    // The candidate itself names the temporary file, so racing processes
    // and threads never share one.
    let temp = state_dir.join(format!("{CLIENT_ID_FILE}.{}.tmp", hex(&candidate)));
    write_synced(&temp, &candidate).map_err(io_error("write the client ID", &temp))?;
    let published = fs::hard_link(&temp, &path);
    let removed = fs::remove_file(&temp);
    match published {
        Ok(()) => File::open(state_dir)
            .and_then(|dir| dir.sync_all())
            .map_err(io_error("sync the state folder", state_dir))?,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(io_error("publish the client ID", &path)(error)),
    }
    removed.map_err(io_error("remove the temporary client ID", &temp))?;
    read_client_id(&path)
}

/// Writes `bytes` to `path`, replacing its content, and syncs the file.
fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// A file name for `host`, which can be any `ssh` destination. ASCII
/// letters, digits, `_`, `@`, `-`, and a `.` after the first byte stay;
/// every other byte becomes `%XX`. No name is then `.`, `..`, or hidden,
/// and no name holds `/`.
pub(crate) fn host_file_name(host: &str) -> String {
    let mut name = String::with_capacity(host.len());
    for (index, byte) in host.bytes().enumerate() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'@' | b'-')
            || (byte == b'.' && index > 0);
        if plain {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    name
}

/// The content of a state file without its newline, or `None` when the
/// file does not exist.
pub(crate) fn read_state_file(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.strip_suffix('\n').unwrap_or(&text).to_owned())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Reads the value of a record with `header`. Another version, including
/// an unversioned record, counts as missing (D-055).
pub(crate) fn read_versioned_state_file(path: &Path, header: &str) -> io::Result<Option<String>> {
    let prefix = format!("{header}\n");
    Ok(read_state_file(path)?.and_then(|text| text.strip_prefix(&prefix).map(str::to_owned)))
}

/// Writes a record with its format `header`; see [`write_state_file`].
pub(crate) fn write_versioned_state_file(path: &Path, header: &str, value: &str) -> io::Result<()> {
    write_state_file(path, &format!("{header}\n{value}"))
}

/// Writes `value` and a newline to a temporary file next to `path`, syncs
/// it, and renames it over `path`, so a reader sees the old or the new
/// value, never a part. It creates the folder first. The temporary name
/// holds the process ID, so parallel processes never share one.
pub(crate) fn write_state_file(path: &Path, value: &str) -> io::Result<()> {
    let dir = path.parent().expect("state files live in a folder");
    fs::create_dir_all(dir)?;
    let mut temp_name = OsString::from(".");
    temp_name.push(path.file_name().unwrap_or(OsStr::new("state")));
    temp_name.push(format!(".{}.tmp", process::id()));
    let temp = dir.join(temp_name);
    write_synced(&temp, format!("{value}\n").as_bytes())?;
    fs::rename(&temp, path)
}

fn read_client_id(path: &Path) -> Result<ClientId, LocalStateError> {
    let bytes = fs::read(path).map_err(|source| LocalStateError::Io {
        action: "read the client ID",
        path: path.to_path_buf(),
        source,
    })?;
    let bytes: [u8; ClientId::LEN] = bytes
        .try_into()
        .map_err(|_| LocalStateError::CorruptClientId(path.to_path_buf()))?;
    Ok(ClientId::from_bytes(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A local folder or state file that the client cannot use.
#[derive(Debug)]
pub enum LocalStateError {
    /// Neither `XDG_STATE_HOME` nor `HOME` names an absolute folder.
    NoHome,
    /// The control socket folder is not usable in an SSH option.
    ControlDir(ControlDirError),
    /// The control socket folder belongs to another user or is open to
    /// other users.
    NotPrivate(PathBuf),
    /// The client ID file does not hold exactly 16 bytes.
    CorruptClientId(PathBuf),
    /// A file system call failed.
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
}

impl Display for LocalStateError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHome => f.write_str("no state folder: set HOME or XDG_STATE_HOME"),
            Self::ControlDir(error) => error.fmt(f),
            Self::NotPrivate(path) => write!(
                f,
                "the SSH control socket folder {} must be a folder of the current user \
                 with mode 0700",
                path.display()
            ),
            Self::CorruptClientId(path) => write!(
                f,
                "the client ID file {} does not hold {} bytes; delete it to create a new ID",
                path.display(),
                ClientId::LEN
            ),
            Self::Io { action, path, .. } => {
                write!(f, "cannot {action} at {}", path.display())
            }
        }
    }
}

impl Error for LocalStateError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::ControlDir(error) => error.source(),
            Self::Io { source, .. } => Some(source),
            Self::NoHome | Self::NotPrivate(_) | Self::CorruptClientId(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "local_state_tests.rs"]
mod tests;
