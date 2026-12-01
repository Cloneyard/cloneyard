use std::path::Path;
use std::process::Command;

use crate::Size;

/// `<exe> holder --socket <socket> --spool <spool> --exit <exit> --cols <n> --rows <n> -- <program> <args>` for `program`, with its environment and directory.
#[must_use]
pub fn command(
    exe: &Path,
    socket: &Path,
    spool: &Path,
    exit: &Path,
    size: Size,
    program: &Command,
) -> Command {
    let mut holder = Command::new(exe);
    holder
        .arg("holder")
        .arg("--socket")
        .arg(socket)
        .arg("--spool")
        .arg(spool)
        .arg("--exit")
        .arg(exit)
        .arg("--cols")
        .arg(size.cols.to_string())
        .arg("--rows")
        .arg(size.rows.to_string())
        .arg("--")
        .arg(program.get_program())
        .args(program.get_args());
    for (name, value) in program.get_envs() {
        match value {
            Some(value) => holder.env(name, value),
            None => holder.env_remove(name),
        };
    }
    if let Some(dir) = program.get_current_dir() {
        holder.current_dir(dir);
    }
    holder
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;
    use std::process::Command;

    use super::command;
    use crate::Size;

    #[test]
    fn the_holder_runs_the_program_after_its_own_arguments_with_its_environment_and_directory() {
        let mut claude = Command::new("/proc/self/exe");
        claude
            .args(["sandbox", "{}", "--", "claude", "--session-id", "2f6c"])
            .env("TERM", "xterm-256color")
            .env_remove("TMUX")
            .current_dir("/data/clones/x/checkout");

        let holder = command(
            Path::new("/proc/self/exe"),
            Path::new("/run/cloneyard/holders/CT-0002.sock"),
            Path::new("/data/clones/x/spool"),
            Path::new("/run/cloneyard/holders/CT-0002.exit"),
            Size {
                cols: 120,
                rows: 40,
            },
            &claude,
        );

        let args: Vec<&OsStr> = holder.get_args().collect();
        let envs: Vec<(&OsStr, Option<&OsStr>)> = holder.get_envs().collect();
        assert_eq!(holder.get_program(), "/proc/self/exe");
        assert_eq!(
            args,
            [
                "holder",
                "--socket",
                "/run/cloneyard/holders/CT-0002.sock",
                "--spool",
                "/data/clones/x/spool",
                "--exit",
                "/run/cloneyard/holders/CT-0002.exit",
                "--cols",
                "120",
                "--rows",
                "40",
                "--",
                "/proc/self/exe",
                "sandbox",
                "{}",
                "--",
                "claude",
                "--session-id",
                "2f6c"
            ]
        );
        assert_eq!(
            envs,
            [
                (OsStr::new("TERM"), Some(OsStr::new("xterm-256color"))),
                (OsStr::new("TMUX"), None)
            ]
        );
        assert_eq!(
            holder.get_current_dir(),
            Some(Path::new("/data/clones/x/checkout"))
        );
    }
}
