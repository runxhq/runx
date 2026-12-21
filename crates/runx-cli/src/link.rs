//! The link's words (`docs/link.md`): `runx link` prints a one-time code
//! for a client, such as the app, to enter, and `runx unlink` ends every
//! link. The runtime's link owns the protocol: the address runx serves it
//! at, or the relay's registration and connection, which the always-on runx
//! holds, and each client's signed messages.

use std::process::ExitCode;

use runx_runtime::WorkspaceEnv;
use runx_runtime::link::{CODE_LIVES_MINUTES, Reach, Through};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPlan {
    Link { through: Option<Through> },
    Unlink,
}

/// Parse `runx link [address]`, `runx link --serve <address>` and
/// `runx unlink`.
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
        ["link"] => Ok(LinkPlan::Link { through: None }),
        ["link", "--serve", address] if !address.starts_with('-') => Ok(LinkPlan::Link {
            through: Some(Through::Serve((*address).to_owned())),
        }),
        ["link", address] if !address.starts_with('-') => Ok(LinkPlan::Link {
            through: Some(Through::Relay((*address).to_owned())),
        }),
        ["unlink"] => Ok(LinkPlan::Unlink),
        _ => {
            Err("usage: runx link [address] | runx link --serve <address> | runx unlink".to_owned())
        }
    }
}

/// How this home's link is reached and stands, when it's linked.
pub(crate) fn link_status(
    workspace: &WorkspaceEnv,
) -> Result<Option<runx_contracts::views::LinkStatus>, String> {
    let Some(reach) = runx_runtime::link::reach(workspace)? else {
        return Ok(None);
    };
    let standing = crate::always_on::link_standing(workspace);
    let (relay, served) = match reach {
        Reach::Relay(relay) => (Some(relay.into()), None),
        Reach::Served(address) => (None, Some(address.into())),
    };
    Ok(Some(runx_contracts::views::LinkStatus {
        relay,
        served,
        connected_since: standing.connected_since,
        why: standing.why,
    }))
}

pub fn run_native_link(plan: LinkPlan, workspace: &WorkspaceEnv) -> ExitCode {
    let said = match plan {
        LinkPlan::Link { through } => link(workspace, through.as_ref()),
        LinkPlan::Unlink => unlink(workspace),
    };
    match said {
        Ok(said) => crate::cli_io::write_stdout_code(&said, 0),
        Err(error) => crate::cli_io::write_stderr_code(&format!("runx: {error}\n"), 1),
    }
}

/// Print a code for a client to enter, serving the link at the address
/// asked, or registering this home with the relay the first time, and say
/// how its links stand.
fn link(workspace: &WorkspaceEnv, through: Option<&Through>) -> Result<String, String> {
    // Served first: a workspace runx can't serve is linked to nothing.
    crate::always_on::serve_workspace(workspace)?;
    crate::always_on::prepare_link(workspace)?;
    let issued = runx_runtime::link::issue_code(workspace, through)?;
    // The always-on runx serves the link, or holds the relay's connection
    // and tells it the code.
    crate::always_on::start_for_link(workspace)?;
    let untold = issued.untold.map_or_else(String::new, |why| {
        format!(
            "A relay this home left hasn't forgotten it yet ({why}): the next `runx link` or `runx unlink` tells it again.\n"
        )
    });
    if matches!(issued.reach, Reach::Served(_)) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let service = crate::always_on::link_standing(workspace);
            if let Some(mode) = service.browser_sign_in {
                if mode != issued.code.is_none() || service.why.is_some() {
                    return Err(format!(
                        "Check browser sign-in configuration and restart the serving process. {untold}"
                    ));
                }
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "The serving process did not confirm its browser access mode. {untold}"
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    let clients = runx_runtime::link::linked_clients(workspace)?;
    let Some(code) = issued.code else {
        return Ok(format!(
            "Open the app at the configured browser sign-in origin.\n{}\n{untold}",
            crate::always_on::link_line(workspace)
        ));
    };
    let shown = code
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-");
    let (enter, reached) = match &issued.reach {
        Reach::Relay(relay) => ("in the app".to_owned(), format!("through {relay}")),
        Reach::Served(address) => (
            format!("in the app at http://{address}/app/, or at your tunnel to it,"),
            format!("served at {address}"),
        ),
    };
    Ok(format!(
        "Enter {shown} {enter} within {CODE_LIVES_MINUTES} minutes.\n{} linked {reached}; {}\n{untold}",
        match clients.len() {
            0 => "No client is".to_owned(),
            1 => "1 client is".to_owned(),
            n => format!("{n} clients are"),
        },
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
            "runx is unlinked: no client reaches it, and nothing dials out. Its relay hasn't forgotten it, so its clients can still change its notifications there ({why}): the next `runx link` or `runx unlink` tells it again\n"
        ),
    })
}
