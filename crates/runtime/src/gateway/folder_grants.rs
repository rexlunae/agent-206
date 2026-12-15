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

impl Gateway {
    /// Attaching a folder outside conversation `thread`'s project is the
    /// user's consent for the conversation to read it (RUN-078, D-20): each
    /// such folder gets a read grant held by the conversation, kept until the
    /// user revokes it, as answering a folder request "this conversation"
    /// does. A file grants nothing. A folder the conversation already holds
    /// for writing, or for good, is left as it is, so attaching never
    /// narrows a grant.
    pub(super) fn grant_attached_folders(
        &self,
        thread: Id,
        attachments: &[a206_core::TextAttachment],
    ) -> Result<()> {
        let folders: Vec<&std::path::Path> = attachments
            .iter()
            .filter_map(|attachment| attachment.path.as_ref())
            .filter(|path| path.kind == a206_core::PathKind::Directory)
            .map(|path| std::path::Path::new(&path.path))
            .collect();
        if folders.is_empty() {
            return Ok(());
        }
        let (root, project) = {
            let store = self.lock()?;
            let project = store.thread(thread)?.project;
            let project = project
                .map(|id| super::project_root(&store, id))
                .transpose()?
                .map(|root| std::fs::canonicalize(&root).unwrap_or(root));
            (store.root.clone(), project)
        };
        let protected = Protected::new(&root);
        let mut granted = Vec::new();
        for folder in folders {
            let path = protected.folder(folder)?;
            if project
                .as_deref()
                .is_some_and(|project| path.starts_with(project))
            {
                continue;
            }
            granted.push(path);
        }
        if granted.is_empty() {
            return Ok(());
        }
        let at = crate::provider::now();
        let mut store = self.lock()?;
        store.thread(thread)?;
        let previous = store.state.settings.folder_grants.clone();
        let mut changed = false;
        for path in granted {
            let held = previous.iter().any(|grant| {
                grant.holder == (FolderHolder::Conversation { id: thread })
                    && grant.expires_at.is_none_or(|end| end > at)
                    && path.starts_with(&grant.path)
                    && (grant.write || grant.expires_at.is_none())
            });
            if held {
                continue;
            }
            let grant = crate::folders::for_conversation(thread, path, false, None, None, at);
            if let Err(error) = crate::folders::add(&mut store.state, grant, at) {
                store.state.settings.folder_grants = previous;
                return Err(error.into());
            }
            changed = true;
        }
        if changed && let Err(error) = store.persist(Some(EventKind::SettingsChanged)) {
            store.state.settings.folder_grants = previous;
            return Err(error.into());
        }
        Ok(())
    }
}
