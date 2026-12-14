//! Folders on the gateway host, as a folder picker shows them. Clients that
//! cannot open the system's own picker on the gateway's disk (the web client,
//! and a desktop app whose gateway is on another computer) browse with these.
use serde::{Deserialize, Serialize};

/// One folder and the folders inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderListing {
    /// The folder's canonical absolute path on the gateway host.
    pub path: String,
    /// The folder above it, or `None` at the filesystem root.
    pub parent: Option<String>,
    /// The gateway user's home folder, a starting place to offer.
    pub home: Option<String>,
    /// The folders inside, sorted by name. Protected folders (gateway state,
    /// credential stores, `/proc`) and names that are not UTF-8 are left out.
    pub entries: Vec<FolderEntry>,
    /// Whether more folders were inside than a listing carries.
    #[serde(default)]
    pub truncated: bool,
}

/// A folder inside a [`FolderListing`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderEntry {
    pub name: String,
    /// Whether the name starts with `.`, which pickers hide by default.
    pub hidden: bool,
}

impl FolderListing {
    /// The absolute path of the entry `name` inside this folder.
    pub fn child(&self, name: &str) -> String {
        if self.path.ends_with('/') || self.path.ends_with('\\') {
            format!("{}{name}", self.path)
        } else {
            format!("{}/{name}", self.path)
        }
    }
}
