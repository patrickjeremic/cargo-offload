//! The dev shell derivation of the calls, with the parallel check of D-021:
//! the calls start with the last known derivation while the evaluation runs
//! on its own thread, and no result counts before the evaluation confirmed
//! the derivation of the call.

use std::{
    panic,
    sync::Arc,
    thread::{self, JoinHandle},
};

use offload_core::{StoreDerivation, WorktreeKey};

use super::CargoError;
use crate::{
    nix::{Flake, NixCli, NixError, NixState, NixSystem},
    runner::CallStop,
};

/// The dev shell derivation of the calls (D-021).
pub(super) enum DevShell {
    /// The last known derivation. The evaluation runs on `check`, and stops
    /// `stop` when it does not give `drv`.
    Assumed {
        drv: StoreDerivation,
        stop: Arc<CallStop>,
        check: JoinHandle<Result<StoreDerivation, NixError>>,
    },
    /// The evaluation gave `drv`. Nothing stops `stop`.
    Confirmed {
        drv: StoreDerivation,
        stop: Arc<CallStop>,
    },
}

/// The result of [`DevShell::settle`].
pub(super) enum Settled {
    /// The calls used the derivation that the evaluation gave.
    Same,
    /// The evaluation gave another derivation; the call must run again.
    Changed,
}

impl DevShell {
    /// With a last known derivation of the worktree and the system, the
    /// calls start with it while the evaluation runs on its own thread.
    /// Without one, the evaluation runs first.
    ///
    /// The thread is not joined on an error path, so a failed call does
    /// not wait for the evaluation; there is no timeout on it (D-033).
    pub(super) fn start(
        flake: &Flake,
        nix: &NixCli,
        state: &NixState,
        worktree: &WorktreeKey,
        system: &NixSystem,
    ) -> Result<Self, CargoError> {
        let stop = Arc::new(CallStop::default());
        let Some(drv) = state.last_known(worktree, system)? else {
            let drv = flake.evaluate(nix, system)?;
            state.remember(worktree, system, &drv)?;
            return Ok(Self::Confirmed { drv, stop });
        };
        let check = thread::spawn({
            let (flake, nix, system) = (flake.clone(), nix.clone(), system.clone());
            let (assumed, stop) = (drv.clone(), Arc::clone(&stop));
            move || {
                let evaluated = flake.evaluate(&nix, &system);
                if evaluated.as_ref().ok() != Some(&assumed) {
                    stop.stop();
                }
                evaluated
            }
        });
        Ok(Self::Assumed { drv, stop, check })
    }

    pub(super) fn drv(&self) -> &StoreDerivation {
        match self {
            Self::Assumed { drv, .. } | Self::Confirmed { drv, .. } => drv,
        }
    }

    pub(super) fn stop(&self) -> &CallStop {
        match self {
            Self::Assumed { stop, .. } | Self::Confirmed { stop, .. } => stop,
        }
    }

    /// Waits for the evaluation and confirms the derivation. A new
    /// derivation becomes the last known one. Its calls get a new stop,
    /// because the evaluation stopped the old one.
    pub(super) fn settle(
        self,
        state: &NixState,
        worktree: &WorktreeKey,
        system: &NixSystem,
    ) -> Result<(Self, Settled), CargoError> {
        let (drv, stop, check) = match self {
            confirmed @ Self::Confirmed { .. } => return Ok((confirmed, Settled::Same)),
            Self::Assumed { drv, stop, check } => (drv, stop, check),
        };
        let evaluated = check
            .join()
            .unwrap_or_else(|payload| panic::resume_unwind(payload))?;
        if evaluated == drv {
            return Ok((Self::Confirmed { drv, stop }, Settled::Same));
        }
        state.remember(worktree, system, &evaluated)?;
        let restarted = Self::Confirmed {
            drv: evaluated,
            stop: Arc::new(CallStop::default()),
        };
        Ok((restarted, Settled::Changed))
    }
}
