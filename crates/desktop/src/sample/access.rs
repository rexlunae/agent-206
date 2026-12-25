//! What agents may reach beside their projects: folders, programs, a trusted
//! project and git accounts.
use super::{MINUTE, id};
use a206_core::folders::{FolderGrant, FolderHolder};
use a206_core::trust::WorkspaceTrustRecord;
use a206_core::{GitCredential, Id, Project, Settings};

/// Add them to `settings`. `asked` is the conversation that was given a
/// folder.
pub fn add(settings: &mut Settings, trusted: &Project, asked: Id, now: u64) {
    let grant = |path: &str, write, holder| FolderGrant {
        id: id(),
        path: path.into(),
        write,
        holder,
        expires_at: None,
        reason: None,
        granted_at: now - 60 * MINUTE,
    };
    let mine = FolderHolder::Conversations;
    let one = FolderHolder::Conversation { id: asked };
    settings.folder_grants = vec![
        FolderGrant {
            expires_at: Some(now + 50 * MINUTE),
            reason: Some("To read last quarter’s numbers".to_owned()),
            ..grant("/home/me/Documents/reports", false, one)
        },
        grant("/home/me/notes", true, mine),
    ];
    settings.trusted_workspaces.insert(
        trusted.root.clone(),
        WorkspaceTrustRecord {
            trusted: true,
            updated_at_ms: 0,
            note: None,
        },
    );
    settings.program_directories = vec!["/opt/homebrew".into()];
    let account = |origin: &str, username: &str, credential: &str| GitCredential {
        origin: origin.to_owned(),
        username: username.to_owned(),
        credential: credential.to_owned(),
        forge: None,
    };
    settings.git_credentials = vec![
        account("https://github.com", "x-access-token", "github-token"),
        account("ssh://git.example.com:22", "git", "deploy-key"),
    ];
}
