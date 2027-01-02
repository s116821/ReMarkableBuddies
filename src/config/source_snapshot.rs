//! In-process provenance of a loaded local file. Never serialized configuration.
use super::*;
use crate::storage::{digest, selection::SelectedReadBudget};
use std::sync::{Arc, RwLock};
#[derive(Clone, Debug)]
pub struct SourceSnapshot {
    path: PathBuf,
    sha256: Option<String>,
    live_revision: Arc<RwLock<Option<String>>>,
    live_preference: Arc<RwLock<Option<PersonalizationSnapshot>>>,
}
impl SourceSnapshot {
    pub(super) fn observed(path: PathBuf, bytes: Option<&[u8]>) -> Self {
        Self::observed_digest(path, bytes.map(digest))
    }

    pub(super) fn observed_digest(path: PathBuf, sha256: Option<String>) -> Self {
        Self {
            path,
            sha256,
            live_revision: Arc::default(),
            live_preference: Arc::default(),
        }
    }
    pub(super) fn live_preference(&self) -> Option<PersonalizationSnapshot> {
        self.live_preference.read().ok()?.clone()
    }

    #[cfg(target_os = "linux")]
    pub(super) fn publish_preference(&self, preference: PersonalizationSnapshot) {
        *self
            .live_preference
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(preference);
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn with_live_revision<T>(
        &self,
        expected: &str,
        publish: impl FnOnce() -> Result<(T, String)>,
    ) -> Result<T> {
        let mut live = self
            .live_revision
            .write()
            .map_err(|_| anyhow::anyhow!("configuration revision unavailable"))?;
        ensure!(
            live.as_deref().or(self.sha256.as_deref()) == Some(expected),
            "configuration differs from live owner"
        );
        let (result, revision) = publish()?;
        *live = Some(revision);
        Ok(result)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn current(&self) -> bool {
        self.check(&mut SelectedReadBudget::new(0, 1, MAX_RECORD as u64, 0))
            .is_ok()
    }
    pub(crate) fn fingerprint(&self) -> (&Path, Option<&str>) {
        (&self.path, self.sha256.as_deref())
    }
    pub(crate) fn check(&self, reads: &mut SelectedReadBudget) -> Result<()> {
        reads.charge(0, 1, 0, 0)?;
        files::safe_path(&self.path)?;
        let live = self
            .live_revision
            .read()
            .map_err(|_| anyhow::anyhow!("configuration revision unavailable"))?;
        if let Some(expected) = live.as_ref().or(self.sha256.as_ref()) {
            let bytes = files::read_with_budget(&self.path, MAX_RECORD as u64, Some(reads))?;
            ensure!(
                digest(&bytes) == *expected,
                "original local configuration changed"
            );
        } else {
            ensure!(
                matches!(std::fs::symlink_metadata(&self.path),Err(error) if error.kind()==std::io::ErrorKind::NotFound),
                "previously absent local configuration changed"
            );
        }
        Ok(())
    }
}
