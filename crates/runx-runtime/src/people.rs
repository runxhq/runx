//! The people a runx home knows (`plans/0.12/contracts/control.md` §1): each
//! an id minted here and a name, so every record names a person by an id no
//! workspace and no machine's user name decides. A home has one person, named
//! from its operating system user the first time it needs one, until pairing
//! adds more. A home that fell back to the workspace knows nobody, as it holds
//! no trust either (identity.md).

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::path::Path;

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::paths::RunxPaths;
use crate::private_file::{
    PrivateFileFault, ensure_private_directory, read_private, replace_private,
};

/// The most a people file may hold.
const MAX_PEOPLE_BYTES: u64 = 1024 * 1024;

/// A person this home knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub created_at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct People {
    people: Vec<Person>,
}

/// Why the home's person can't be read or made.
#[derive(Debug, Error)]
pub enum PeopleError {
    #[error(
        "the runx home fell back to the workspace, so it knows no person a repository couldn't ship: set HOME or RUNX_HOME"
    )]
    HomeFellBack,
    #[error("{path} {fault}")]
    File {
        path: String,
        fault: PrivateFileFault,
    },
    #[error("{path} could not be read or written: {message}")]
    Io { path: String, message: String },
    #[error("{path} is not a people file: {message}")]
    Malformed { path: String, message: String },
}

/// The home's person, made the first time it's needed and named `name`.
///
/// # Errors
///
/// Returns why the person can't be read or made: a home that fell back, or a
/// people file that can't be read or written.
pub fn the_person(paths: &RunxPaths, name: &str, now: &str) -> Result<Person, PeopleError> {
    if paths.home_fell_back() {
        return Err(PeopleError::HomeFellBack);
    }
    let file = paths.people();
    let home = paths.home();
    ensure_private_directory(home).map_err(|fault| PeopleError::File {
        path: home.display().to_string(),
        fault,
    })?;
    let lock_path = home.join("people.lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|error| io(&lock_path, &error))?;
    lock.lock_exclusive()
        .map_err(|error| io(&lock_path, &error))?;
    let mut people = read(&file)?;
    if let Some(person) = people.people.first() {
        return Ok(person.clone());
    }
    let person = Person {
        id: crate::mint_id("person").map_err(|()| PeopleError::Io {
            path: "the system's random source".to_owned(),
            message: "could not be read".to_owned(),
        })?,
        name: name.to_owned(),
        created_at: now.to_owned(),
    };
    people.people.push(person.clone());
    let bytes = serde_json::to_vec_pretty(&people).map_err(|error| PeopleError::Io {
        path: file.display().to_string(),
        message: error.to_string(),
    })?;
    replace_private(&file, &bytes).map_err(|fault| PeopleError::File {
        path: file.display().to_string(),
        fault,
    })?;
    drop(lock);
    Ok(person)
}

fn read(file: &Path) -> Result<People, PeopleError> {
    let Some(bytes) = read_private(file, MAX_PEOPLE_BYTES).map_err(|fault| PeopleError::File {
        path: file.display().to_string(),
        fault,
    })?
    else {
        return Ok(People::default());
    };
    let people: People =
        serde_json::from_slice(&bytes).map_err(|error| PeopleError::Malformed {
            path: file.display().to_string(),
            message: error.to_string(),
        })?;
    // One entry per id, or the file is not one runx wrote.
    let mut ids = BTreeSet::new();
    if let Some(twice) = people.people.iter().find(|person| !ids.insert(&person.id)) {
        return Err(PeopleError::Malformed {
            path: file.display().to_string(),
            message: format!("{} is listed twice", twice.id),
        });
    }
    Ok(people)
}

fn io(path: &Path, error: &std::io::Error) -> PeopleError {
    PeopleError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{PeopleError, the_person};
    use crate::paths::RunxPaths;

    #[test]
    fn the_home_mints_its_person_once_and_a_fallen_back_home_knows_nobody()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let env = BTreeMap::from([(
            "RUNX_HOME".to_owned(),
            temp.path().join("home").display().to_string(),
        )]);
        let paths = RunxPaths::resolve(&env, temp.path());
        let first = the_person(&paths, "kam", "2026-11-20T00:00:00Z")?;
        assert!(first.id.starts_with("person_"), "{}", first.id);
        assert_eq!(first.name, "kam");
        let again = the_person(&paths, "someone else", "2026-11-21T00:00:00Z")?;
        assert_eq!(again, first, "the home's person is minted once");

        let fell_back = RunxPaths::resolve(&BTreeMap::new(), temp.path());
        assert!(fell_back.home_fell_back());
        assert!(matches!(
            the_person(&fell_back, "kam", "2026-11-20T00:00:00Z"),
            Err(PeopleError::HomeFellBack)
        ));
        Ok(())
    }
}
