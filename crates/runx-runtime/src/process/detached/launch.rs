//! Spawning a process's supervisor: the runx binary that is running now,
//! given the child's environment and nothing else, detached from its caller.

use std::collections::BTreeMap;
use std::io::{self, BufRead as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use super::supervisor::SUPERVISOR_FLAG;

/// Start the supervisor of process `id`, and hear on what this returns once
/// it confirmed the start, or ended before: the line it writes as it
/// confirms, or the end of its output.
pub(super) fn supervisor(
    project: &Path,
    id: &str,
    env: &BTreeMap<String, String>,
) -> io::Result<mpsc::Receiver<()>> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(SUPERVISOR_FLAG)
        .arg(project)
        .arg(id)
        .env_clear()
        .envs(env)
        .current_dir(project)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        // Out of the host's kill-on-close job, which lets it break away.
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        command.creation_flags(
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB,
        );
    }
    let mut child = crate::process::with_spawn_lock(|| command.spawn())?;
    let said = child.stdout.take();
    // Reaped when it exits, so a long-lived caller collects no zombies.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    let (confirmed, heard) = mpsc::channel();
    std::thread::spawn(move || {
        if let Some(said) = said {
            let _ = io::BufReader::new(said).read_line(&mut String::new());
        }
        let _ = confirmed.send(());
    });
    Ok(heard)
}
