//! How a supervised process starts on Unix: through `/bin/sh`, so a command
//! that cannot be found is named as the tool's own failure rather than as the
//! shell's error. A process runx starts is a trusted host process and has
//! what runx itself has: runx sets no CPU, file, descriptor or memory limit of
//! its own on it. How long or how large its work may run is the work's to
//! declare, and a process that dies is seen when it exits.

#[cfg(unix)]
use super::ProcessSpec;

#[cfg(unix)]
pub(super) const LAUNCH_SHELL: &str = "/bin/sh";
#[cfg(unix)]
const LAUNCH_ARG0: &str = "runx-launch";
#[cfg(unix)]
const MISSING_COMMAND_CHECK: &str = "{ command -v \"$1\" >/dev/null 2>&1 || { printf '%s is not installed or not on PATH\\n' \"$1\" >&2; exit 127; }; }";

/// The shell's arguments for `spec`: the command and its arguments are
/// passed as positional parameters, never written into the script.
#[cfg(unix)]
pub(super) fn launch_args(spec: &ProcessSpec) -> Vec<String> {
    let mut args = vec![
        "-c".to_owned(),
        format!("{MISSING_COMMAND_CHECK} && exec \"$@\""),
        LAUNCH_ARG0.to_owned(),
        spec.command.clone(),
    ];
    args.extend(spec.args.iter().cloned());
    args
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn launch_args_do_not_interpolate_the_requested_command() {
        let spec = ProcessSpec::new("test", "echo $(touch should-not-run)", 128)
            .args(vec!["hello; rm -rf /".to_owned()]);
        assert_eq!(
            launch_args(&spec),
            vec![
                "-c".to_owned(),
                format!("{MISSING_COMMAND_CHECK} && exec \"$@\""),
                LAUNCH_ARG0.to_owned(),
                "echo $(touch should-not-run)".to_owned(),
                "hello; rm -rf /".to_owned(),
            ]
        );
    }
}
