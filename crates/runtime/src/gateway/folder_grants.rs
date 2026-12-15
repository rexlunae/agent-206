//! The user's own folder grant operations (FILE-030, FILE-031).
use super::{Gateway, Reply, Result};
use crate::folders::{FolderError, Protected};
use a206_core::{
    EventKind, Id,
    folders::{FolderGrant, FolderGrantDraft, FolderHolder, MAX_DURATION},
};

impl Gateway {
    /// Let agents use a folder outside a project, as the user chose. The
    /// folder is checked and stored canonical; a grant with the same folder
    /// and holder is replaced.
    pub(super) fn grant_folder(&self, draft: FolderGrantDraft) -> Result<Reply> {
        if draft
            .seconds
            .is_some_and(|seconds| !(60..=MAX_DURATION).contains(&seconds))
        {
            return Err(FolderError::Duration.into());
        }
        let home = crate::folders::home();
        let path = crate::folders::absolute(
            draft.path.to_str().ok_or(FolderError::NotAbsolute)?,
            home.as_deref(),
        )
        .ok_or(FolderError::NotAbsolute)??;
        let root = self.lock()?.root.clone();
        let path = Protected::new(&root).folder(&path)?;
        let at = crate::provider::now();
        let mut store = self.lock()?;
        match &draft.holder {
            FolderHolder::Conversation { id } => {
                store.thread(*id).map_err(|_| FolderError::NoConversation)?;
            }
            FolderHolder::Agent { .. } | FolderHolder::Conversations => {}
        }
        let previous = store.state.settings.folder_grants.clone();
        crate::folders::add(
            &mut store.state,
            FolderGrant {
                id: Id::new_v4(),
                path,
                write: draft.write,
                holder: draft.holder,
                expires_at: draft.seconds.map(|seconds| at.saturating_add(seconds)),
                reason: None,
                granted_at: at,
            },
            at,
        )
        .inspect_err(|_| store.state.settings.folder_grants = previous.clone())?;
        if let Err(error) = store.persist(Some(EventKind::SettingsChanged)) {
            store.state.settings.folder_grants = previous;
            return Err(error.into());
        }
        Ok(Reply::Ok)
    }

    /// Withdraw a folder grant. Calls already running that relied on it are
    /// refused at their next file access (FILE-032).
    pub(super) fn revoke_folder(&self, id: Id) -> Result<Reply> {
        {
            let mut store = self.lock()?;
            let previous = store.state.settings.folder_grants.clone();
            let grants = &mut store.state.settings.folder_grants;
            let before = grants.len();
            grants.retain(|grant| grant.id != id);
            if grants.len() == before {
                return Err(FolderError::NotFound.into());
            }
            crate::folders::prune(&mut store.state, crate::provider::now());
            if let Err(error) = store.persist(Some(EventKind::SettingsChanged)) {
                store.state.settings.folder_grants = previous;
                return Err(error.into());
            }
        }
        self.policy_changed();
        self.grants_changed()?;
        Ok(Reply::Ok)
    }
}
