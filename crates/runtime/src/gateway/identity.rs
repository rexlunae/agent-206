//! The gateway's own identity (GW-024): a random id made once for its data
//! directory and kept there. A client's name for a gateway can later point
//! somewhere else; this id does not move with the name, so a link made on one
//! gateway never opens on another that took over its name.
use std::{io::Write as _, path::Path};
use uuid::Uuid;

/// The file in the data directory that holds the id.
pub(crate) const FILE: &str = "gateway-id";

#[derive(Debug, thiserror::Error)]
pub(crate) enum IdentityError {
    #[error("could not read the gateway's id")]
    Read(#[source] std::io::Error),
    #[error("could not save the gateway's id")]
    Write(#[source] std::io::Error),
    #[error("the gateway's id file is damaged")]
    Damaged(#[source] uuid::Error),
}

/// The gateway's id, made and saved the first time. A second gateway racing
/// to make it reads the one that was saved first.
pub(crate) fn identity(root: &Path) -> Result<Uuid, IdentityError> {
    let path = root.join(FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => return Uuid::parse_str(text.trim()).map_err(IdentityError::Damaged),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(IdentityError::Read(error)),
    }
    let id = Uuid::new_v4();
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(IdentityError::Write)?;
    writeln!(file, "{id}").map_err(IdentityError::Write)?;
    file.as_file().sync_all().map_err(IdentityError::Write)?;
    match file.persist_noclobber(&path) {
        Ok(_) => Ok(id),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let text = std::fs::read_to_string(&path).map_err(IdentityError::Read)?;
            Uuid::parse_str(text.trim()).map_err(IdentityError::Damaged)
        }
        Err(error) => Err(IdentityError::Write(error.error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gateway_keeps_the_id_it_made_and_another_directory_gets_its_own() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let id = identity(first.path()).unwrap();
        assert_eq!(identity(first.path()).unwrap(), id);
        assert_ne!(identity(second.path()).unwrap(), id);
    }

    #[test]
    fn a_damaged_id_is_refused_rather_than_replaced() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(FILE), "not an id\n").unwrap();
        assert!(matches!(
            identity(root.path()),
            Err(IdentityError::Damaged(_))
        ));
        assert_eq!(
            std::fs::read_to_string(root.path().join(FILE)).unwrap(),
            "not an id\n"
        );
    }
}
