use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::{self, ExitCode};

use anyhow::Context as _;
use cloneyard_daemon::spool;
use cloneyard_holder::{Holder, Report, Size, exit_code};
use tokio::signal::unix::{SignalKind, signal};

/// Holds `command` on a PTY of `size`, serves it on `socket` and writes each state it reports into `spool`; prints `ready` once the socket listens, leaves the program's code in `exit` when given, and exits with it.
pub(crate) fn run(
    socket: &Path,
    spool: &Path,
    exit: Option<&Path>,
    size: Size,
    command: &[OsString],
) -> ExitCode {
    match hold(socket, spool, exit, size, command) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(u8::MAX)),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn hold(
    socket: &Path,
    spool: &Path,
    exit: Option<&Path>,
    size: Size,
    command: &[OsString],
) -> anyhow::Result<i32> {
    let (program, args) = command.split_first().context("no program to hold")?;
    let mut program = process::Command::new(program);
    program.args(args);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    runtime.block_on(async {
        let mut terminate = signal(SignalKind::terminate()).context("cannot handle SIGTERM")?;
        let mut holder = Holder::start(socket, size, program)?;
        if let Some(exit) = exit {
            holder = holder.exit_code_in(exit.to_owned());
        }
        let mut stdout = io::stdout();
        writeln!(stdout, "ready")
            .and_then(|()| stdout.flush())
            .context("cannot write to stdout")?;
        let spool = spool.to_owned();
        let sink = move |report: &Report| {
            let written = serde_json::to_vec(report)
                .map_err(anyhow::Error::from)
                .and_then(|payload| spool::write(&spool, spool::TERMINAL_STATE, &payload));
            if let Err(error) = written {
                eprintln!("cannot write a terminal state: {error:#}");
            }
        };
        let status = holder
            .serve(sink, async move {
                terminate.recv().await;
            })
            .await?;
        Ok(exit_code(status))
    })
}
