use std::io::{self, IsTerminal as _, Write as _};
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, bail};
use cloneyard_api::clone::{Attach, AttachError, Handle, Resize, TerminalParams};
use cloneyard_api::system::Ping;
use cloneyard_holder::Scanner;
use cloneyard_rpc::ClientError;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::termios::{OptionalActions, QueueSelector, Termios, tcflush, tcgetattr, tcgetwinsize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, BufReader, Stdout};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use crate::connection::{self, DaemonClient};
use crate::output;

/// Ctrl+], as a terminal sends it, which detaches.
const DETACH: u8 = 0x1d;

/// Ctrl+] in the kitty keyboard protocol, which Claude Code may turn on in an attached terminal.
const DETACH_KITTY: &[u8] = b"\x1b[93;5u";

/// How often the reader of the keys looks whether it should stop.
const KEY_POLL: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 100_000_000,
};

/// How the terminal came off the clone.
enum End {
    /// Ctrl+], or a signal to `cy attach`.
    Detached,
    /// The daemon closed the stream while it still answers, as the clone's `claude` ended.
    Ended,
}

/// Attaches this terminal to an interactive clone, in raw mode and at its size, until Ctrl+] or the clone's end, attaching again once a daemon that went away is back, and then gives the terminal back as it found it.
pub(crate) fn run(handle: Handle) -> anyhow::Result<()> {
    if !io::stdin().is_terminal() {
        bail!("cy attach needs a terminal on stdin");
    }
    let socket = connection::socket()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the tokio runtime")?;
    let raw = Raw::enter()?;
    let mut scanner = Scanner::new();
    let attached = runtime.block_on(attach(&socket, handle, &mut scanner));
    let restored = restore(&scanner);
    drop(raw);
    // What was typed after the end would otherwise reach the shell.
    let _ = tcflush(io::stdin(), QueueSelector::IFlush);
    restored?;
    match attached? {
        End::Detached => output::line(format_args!("detached from {handle}"))?,
        End::Ended => output::line(format_args!("clone {handle} ended"))?,
    }
    Ok(())
}

async fn attach(socket: &Path, handle: Handle, scanner: &mut Scanner) -> anyhow::Result<End> {
    let mut stdout = tokio::io::stdout();
    show(&mut stdout, CLEAR).await?;
    let Attached {
        mut from_clone,
        mut to_clone,
        mut control,
    } = match open(socket, handle).await? {
        Opened::Attached(attached) => attached,
        Opened::NotYet(error) | Opened::Failed(error) => return Err(error),
    };
    let mut window = signal(SignalKind::window_change()).context("cannot handle SIGWINCH")?;
    let mut terminate = signal(SignalKind::terminate()).context("cannot handle SIGTERM")?;
    let mut hangup = signal(SignalKind::hangup()).context("cannot handle SIGHUP")?;
    let (keys, mut typed) = mpsc::channel(64);
    let stop = Arc::new(AtomicBool::new(false));
    let reader = thread::spawn({
        let stop = Arc::clone(&stop);
        move || read_keys(&stop, &keys)
    });
    let mut buffer = vec![0; 64 * 1024];
    let end = loop {
        tokio::select! {
            read = from_clone.read(&mut buffer) => match read {
                Ok(0) | Err(_) => {
                    if answers(&control).await {
                        break Ok(End::Ended);
                    }
                    let waited = tokio::select! {
                        waited = wait(socket, handle, &mut stdout, &mut typed) => waited,
                        _ = terminate.recv() => Ok(Waited::Detached),
                        _ = hangup.recv() => Ok(Waited::Detached),
                    };
                    match waited {
                        Ok(Waited::Back(attached)) => {
                            Attached { from_clone, to_clone, control } = attached;
                        }
                        Ok(Waited::Ended) => break Ok(End::Ended),
                        Ok(Waited::Detached) => break Ok(End::Detached),
                        Err(error) => break Err(error),
                    }
                }
                Ok(read) => {
                    scanner.scan(&buffer[..read]);
                    if let Err(error) = show(&mut stdout, &buffer[..read]).await {
                        break Err(error);
                    }
                }
            },
            keys = typed.recv() => {
                let Some(keys) = keys else {
                    break Ok(End::Detached);
                };
                let detach = detach_at(&keys);
                // A stream that no longer takes keys shows its end at the next read, which tells an ended clone from a daemon that went away.
                let _ = to_clone.write_all(&keys[..detach.unwrap_or(keys.len())]).await;
                if detach.is_some() {
                    break Ok(End::Detached);
                }
            },
            _ = window.recv() => {
                tokio::spawn(resize(Arc::clone(&control), handle));
            },
            _ = terminate.recv() => break Ok(End::Detached),
            _ = hangup.recv() => break Ok(End::Detached),
        }
    };
    stop.store(true, Ordering::Relaxed);
    drop(typed);
    let _ = reader.join();
    end
}

/// What clears the terminal and puts the cursor at its top left.
const CLEAR: &[u8] = b"\x1b[H\x1b[2J";

/// What `cy attach` prints while the daemon is away.
const WAITING: &[u8] = b"\r\nthe daemon is gone; waiting for it, Ctrl+] detaches\r\n";

/// How often `cy attach` tries to attach again while the daemon is away.
const RETRY: Duration = Duration::from_millis(250);

/// How long the daemon has to answer a ping before `cy attach` takes it as gone.
const PING: Duration = Duration::from_secs(2);

/// How long an attempt to attach again may take before `cy attach` tries anew, longer than a holder has to start.
const ATTEMPT: Duration = Duration::from_secs(15);

/// The second connection to the daemon, which a resize holds only while the daemon answers it.
type Control = Arc<tokio::sync::Mutex<DaemonClient>>;

/// A terminal attached to a clone: the stream of its terminal, and a second connection to the daemon for resizes and to tell that the daemon is there.
struct Attached {
    from_clone: BufReader<OwnedReadHalf>,
    to_clone: OwnedWriteHalf,
    control: Control,
}

/// How an attempt to attach went.
enum Opened {
    Attached(Attached),
    /// The daemon isn't there, or closed a connection before it answered.
    NotYet(anyhow::Error),
    /// The daemon refused or failed the attach.
    Failed(anyhow::Error),
}

/// Attaches to clone `handle` through the daemon at `socket`, at the size of this terminal.
async fn open(socket: &Path, handle: Handle) -> anyhow::Result<Opened> {
    let (control, mut client) =
        match tokio::try_join!(connection::connect(socket), connection::connect(socket)) {
            Ok(connected) => connected,
            Err(error) => return Ok(Opened::NotYet(error)),
        };
    let (cols, rows) = size();
    match client
        .request::<Attach>(TerminalParams { handle, cols, rows })
        .await
    {
        Ok(_) => {}
        Err(error @ (ClientError::Io(_) | ClientError::Closed)) => {
            return Ok(Opened::NotYet(error.into()));
        }
        Err(error) => return Ok(Opened::Failed(error.into())),
    }
    let control = Arc::new(tokio::sync::Mutex::new(control));
    if !answers(&control).await {
        return Ok(Opened::NotYet(anyhow::anyhow!("the daemon went away")));
    }
    let (from_clone, to_clone) = client.into_parts();
    Ok(Opened::Attached(Attached {
        from_clone,
        to_clone,
        control,
    }))
}

/// Whether the daemon answers a ping on `control`.
async fn answers(control: &Control) -> bool {
    tokio::time::timeout(PING, async {
        control.lock().await.request::<Ping>(()).await
    })
    .await
    .is_ok_and(|answered| answered.is_ok())
}

/// Sends the clone the terminal's new size on `control`.
async fn resize(control: Control, handle: Handle) {
    let (cols, rows) = size();
    let _ = control
        .lock()
        .await
        .request::<Resize>(TerminalParams { handle, cols, rows })
        .await;
}

/// How a wait for the daemon ended.
enum Waited {
    Back(Attached),
    /// The clone has ended meanwhile.
    Ended,
    Detached,
}

/// Says that the daemon is gone and tries to attach again until it answers, dropping what is typed meanwhile, or until Ctrl+].
async fn wait(
    socket: &Path,
    handle: Handle,
    stdout: &mut Stdout,
    typed: &mut mpsc::Receiver<Vec<u8>>,
) -> anyhow::Result<Waited> {
    show(stdout, WAITING).await?;
    let mut attempt = pin!(retry(socket, handle, Duration::ZERO));
    loop {
        tokio::select! {
            opened = &mut attempt => match opened? {
                Opened::Attached(attached) => {
                    show(stdout, CLEAR).await?;
                    return Ok(Waited::Back(attached));
                }
                Opened::NotYet(_) => attempt.set(retry(socket, handle, RETRY)),
                Opened::Failed(error) => {
                    return match error.downcast_ref::<ClientError<AttachError>>() {
                        Some(ClientError::Method(AttachError::Ended { .. })) => Ok(Waited::Ended),
                        _ => Err(error),
                    };
                }
            },
            keys = typed.recv() => match keys {
                Some(keys) if detach_at(&keys).is_none() => {}
                _ => return Ok(Waited::Detached),
            },
        }
    }
}

/// An attempt to attach after `delay`, which takes a daemon that doesn't answer within [`ATTEMPT`] as not there yet.
async fn retry(socket: &Path, handle: Handle, delay: Duration) -> anyhow::Result<Opened> {
    tokio::time::sleep(delay).await;
    tokio::time::timeout(ATTEMPT, open(socket, handle))
        .await
        .unwrap_or_else(|_| Ok(Opened::NotYet(anyhow::anyhow!("the daemon did not answer"))))
}

/// Writes `bytes` to the terminal at once.
async fn show(stdout: &mut Stdout, bytes: &[u8]) -> anyhow::Result<()> {
    stdout
        .write_all(bytes)
        .await
        .context("cannot write to the terminal")?;
    stdout.flush().await.context("cannot write to the terminal")
}

/// The size of the terminal on stdin, as columns and rows, or 80x24 when it tells none.
fn size() -> (u16, u16) {
    match tcgetwinsize(io::stdin()) {
        Ok(size) if size.ws_col > 0 && size.ws_row > 0 => (size.ws_col, size.ws_row),
        _ => (80, 24),
    }
}

/// Reads the keys typed on stdin into `keys` until `stop` is set, stdin ends or nobody takes them.
fn read_keys(stop: &AtomicBool, keys: &mpsc::Sender<Vec<u8>>) {
    let stdin = io::stdin();
    let mut buffer = [0; 4096];
    while !stop.load(Ordering::Relaxed) {
        let mut ready = [PollFd::new(&stdin, PollFlags::IN)];
        match poll(&mut ready, Some(&KEY_POLL)) {
            Ok(0) | Err(Errno::INTR) => continue,
            Ok(_) => {}
            Err(_) => return,
        }
        match rustix::io::read(&stdin, &mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                if keys.blocking_send(buffer[..read].to_vec()).is_err() {
                    return;
                }
            }
            Err(Errno::INTR | Errno::AGAIN) => {}
            Err(_) => return,
        }
    }
}

/// Where in `keys` the user pressed Ctrl+], if they did.
fn detach_at(keys: &[u8]) -> Option<usize> {
    let plain = keys.iter().position(|key| *key == DETACH);
    let kitty = keys
        .windows(DETACH_KITTY.len())
        .position(|window| window == DETACH_KITTY);
    match (plain, kitty) {
        (Some(plain), Some(kitty)) => Some(plain.min(kitty)),
        (plain, kitty) => plain.or(kitty),
    }
}

/// Turns off what the clone turned on in this terminal, the private modes and the keyboard protocols, shows the cursor and moves to a new line.
fn restore(scanner: &Scanner) -> anyhow::Result<()> {
    let mut stdout = io::stdout();
    stdout
        .write_all(&restoring(scanner))
        .and_then(|()| stdout.flush())
        .context("cannot write to the terminal")
}

fn restoring(scanner: &Scanner) -> Vec<u8> {
    let mut sequence = Vec::new();
    let on: Vec<String> = scanner
        .modes()
        .iter()
        .filter(|(mode, on)| **on && **mode != CURSOR)
        .map(|(mode, _)| mode.to_string())
        .collect();
    if !on.is_empty() {
        sequence.extend_from_slice(format!("\x1b[?{}l", on.join(";")).as_bytes());
    }
    let keyboard = scanner.keyboard();
    if keyboard.kitty > 0 {
        sequence.extend_from_slice(format!("\x1b[<{}u", keyboard.kitty).as_bytes());
    }
    if keyboard.modify_other_keys {
        sequence.extend_from_slice(b"\x1b[>4m");
    }
    sequence.extend_from_slice(b"\x1b[0m\x1b[?25h\r\n");
    sequence
}

/// The private mode that shows the cursor.
const CURSOR: u16 = 25;

/// The terminal on stdin in raw mode, until this drops and puts back its settings.
struct Raw {
    saved: Termios,
}

impl Raw {
    fn enter() -> anyhow::Result<Self> {
        let stdin = io::stdin();
        let saved = tcgetattr(&stdin).context("cannot read the settings of the terminal")?;
        let mut raw = saved.clone();
        raw.make_raw();
        rustix::termios::tcsetattr(&stdin, OptionalActions::Now, &raw)
            .context("cannot put the terminal in raw mode")?;
        Ok(Self { saved })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = rustix::termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.saved);
    }
}

#[cfg(test)]
mod tests {
    use cloneyard_holder::Scanner;

    use super::{detach_at, restoring};

    #[test]
    fn ctrl_close_bracket_detaches_as_a_byte_or_in_the_kitty_protocol() {
        let found = [
            detach_at(b"abc\x1ddef"),
            detach_at(b"ab\x1b[93;5u"),
            detach_at(b"\x1b[93;5u\x1d"),
            detach_at(b"\x1b[93;5"),
            detach_at(b"plain keys\r"),
        ];

        assert_eq!(found, [Some(3), Some(2), Some(0), None, None]);
    }

    #[test]
    fn the_terminal_gets_back_the_modes_the_keyboard_and_the_cursor_it_had() {
        let mut scanner = Scanner::new();
        scanner.scan(b"\x1b[?2004h\x1b[?1004h\x1b[?25l\x1b[?1049h\x1b[?1049l\x1b[>1u\x1b[>4;2m");

        let restored = restoring(&scanner);

        assert_eq!(
            String::from_utf8(restored).unwrap(),
            "\x1b[?1004;2004l\x1b[<1u\x1b[>4m\x1b[0m\x1b[?25h\r\n"
        );
    }

    #[test]
    fn a_clone_that_turned_nothing_on_leaves_only_the_cursor_shown() {
        assert_eq!(restoring(&Scanner::new()), b"\x1b[0m\x1b[?25h\r\n");
    }
}
