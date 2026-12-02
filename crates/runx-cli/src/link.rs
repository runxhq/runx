//! The link's words (`docs/link.md`): `runx link` prints a one-time code
//! for a client, such as the app, to enter, and `runx unlink` ends every
//! link. The runtime's link owns the protocol: the relay's registration, its
//! connection, which the always-on runx holds, and each client's signed
//! messages.

use std::process::ExitCode;

use runx_runtime::WorkspaceEnv;
use runx_runtime::link::CODE_LIVES_MINUTES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPlan {
    Link { address: Option<String> },
    Unlink,
}

/// Parse `runx link [address]` and `runx unlink`.
///
/// # Errors
///
/// Returns the usage when the words don't make either.
pub fn parse_link_plan(args: &[std::ffi::OsString]) -> Result<LinkPlan, String> {
    let words = args
        .iter()
        .map(|arg| arg.to_str().ok_or("arguments must be UTF-8"))
        .collect::<Result<Vec<_>, _>>()?;
    match words.as_slice() {
        ["link"] => Ok(LinkPlan::Link { address: None }),
        ["link", address] if !address.starts_with('-') => Ok(LinkPlan::Link {
            address: Some((*address).to_owned()),
        }),
        ["unlink"] => Ok(LinkPlan::Unlink),
        _ => Err("usage: runx link [address] | runx unlink".to_owned()),
    }
}

/// This home's relay, and how its connection stands, when it's linked.
pub(crate) fn link_status(
    workspace: &WorkspaceEnv,
) -> Result<Option<runx_contracts::views::LinkStatus>, String> {
    let Some(relay) = runx_runtime::link::relay(workspace)? else {
        return Ok(None);
    };
    let standing = crate::always_on::link_standing(workspace);
    Ok(Some(runx_contracts::views::LinkStatus {
        relay: relay.into(),
        connected_since: standing.connected_since,
        why: standing.why,
    }))
}

pub fn run_native_link(plan: LinkPlan, workspace: &WorkspaceEnv) -> ExitCode {
    let said = match plan {
        LinkPlan::Link { address } => link(workspace, address.as_deref()),
        LinkPlan::Unlink => unlink(workspace),
    };
    match said {
        Ok(said) => crate::cli_io::write_stdout_code(&said, 0),
        Err(error) => crate::cli_io::write_stderr_code(&format!("runx: {error}\n"), 1),
    }
}

/// Print a code for a client to enter, registering this home with the relay
/// the first time, and say how its links stand.
fn link(workspace: &WorkspaceEnv, address: Option<&str>) -> Result<String, String> {
    let issued = runx_runtime::link::issue_code(workspace, address)?;
    crate::always_on::serve_workspace(workspace)?;
    // The always-on runx holds the relay's connection and tells it the code.
    crate::always_on::start_for_link(workspace)?;
    let clients = runx_runtime::link::linked_clients(workspace)?;
    let shown = issued
        .code
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-");
    Ok(format!(
        "Enter {shown} in the app within {CODE_LIVES_MINUTES} minutes.\n{} linked through {}; {}\n",
        match clients.len() {
            0 => "No client is".to_owned(),
            1 => "1 client is".to_owned(),
            n => format!("{n} clients are"),
        },
        issued.relay,
        crate::always_on::link_line(workspace),
    ))
}

fn unlink(workspace: &WorkspaceEnv) -> Result<String, String> {
    let untold = runx_runtime::link::unlink(workspace)?;
    crate::always_on::ring(workspace);
    Ok(match untold {
        None => {
            "runx is unlinked: no client reaches it, nothing dials out, and its relay forgot it\n"
                .to_owned()
        }
        Some(why) => format!(
            "runx is unlinked: no client reaches it, and nothing dials out. Its relay hasn't forgotten it, so its clients can still change its notifications there ({why}): run `runx unlink` again once the relay is reachable\n"
        ),
    })
}
