use std::path::Path;

use crate::engine::InstallAction;
use crate::error::Result;
use crate::manifest::{InstallScope, InstallerManifest};
use crate::traits::{CancellationToken, ProgressSink, SystemAdapter};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomStepPhase {
    PreExtract,
    PostExtract,
    PostRegister,
    PreUninstall,
    PostUninstall,
}

pub struct StepContext<'a> {
    pub manifest: &'a InstallerManifest,
    pub action: InstallAction,
    pub scope: InstallScope,
    pub install_dir: &'a Path,
    pub sys: &'a dyn SystemAdapter,
    pub progress: &'a dyn ProgressSink,
    pub cancel: &'a CancellationToken,
}

pub trait CustomStep: Send + Sync {
    fn id(&self) -> &str;

    fn phase(&self) -> CustomStepPhase;

    fn execute(&self, ctx: &StepContext<'_>) -> Result<()>;

    fn rollback(&self, ctx: &StepContext<'_>) -> Result<()> {
        let _ = ctx;
        Ok(())
    }
}
