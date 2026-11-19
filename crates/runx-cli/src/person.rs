//! Who acts at this terminal (`plans/0.12/contracts/control.md` §1): the runx
//! home's person, made the first time it's needed and named from the
//! operating system's user, and whatever agent runs `runx` in a shell here.

use chrono::Utc;
use runx_contracts::{Actor, Answerers};
use runx_runtime::WorkspaceEnv;
use runx_runtime::people::{PeopleError, the_person};

/// The home's person, as this terminal acts for them. `None` when the home
/// fell back to the workspace, which knows nobody.
fn person(workspace: &WorkspaceEnv) -> Result<Option<Actor>, String> {
    let name = workspace
        .env()
        .get("USER")
        .or_else(|| workspace.env().get("USERNAME"))
        .map_or("you", String::as_str);
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    match the_person(workspace.paths(), name, &now) {
        Ok(person) => Ok(Some(Actor::person_at_terminal(person.id.into()))),
        Err(PeopleError::HomeFellBack) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// The person acting at this terminal, for a command only a person makes.
pub(crate) fn actor(workspace: &WorkspaceEnv) -> Result<Actor, String> {
    person(workspace)?.ok_or_else(|| PeopleError::HomeFellBack.to_string())
}

/// Who a resume brought at this terminal comes from: its person, when the
/// home knows one, and whatever agent runs here.
pub(crate) fn answerers(workspace: &WorkspaceEnv) -> Result<Answerers, String> {
    Ok(Answerers {
        person: person(workspace)?,
        agent: Actor::agent_at_terminal(),
    })
}
