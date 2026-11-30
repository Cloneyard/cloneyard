use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use anyhow::{Context as _, bail};
use cloneyard_api::clone::{Attach, Handle, Resize, TerminalParams};
use cloneyard_holder::Scanner;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::termios::{OptionalActions, QueueSelector, Termios, tcflush, tcgetattr, tcgetwinsize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use crate::connection;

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
    /// The daemon closed the stream, as the clone's `claude` ended.
    Ended,
}

/// Attaches this terminal to an interactive clone, in raw mode and at its size, until Ctrl+] or the clone's end, and then gives the terminal back as it found it.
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
        End::Detached => println!("detached from {handle}"),
        End::Ended => println!("clone {handle} ended"),
    }
    Ok(())
}

async fn attach(socket: &Path, handle: Handle, scanner: &mut Scanner) -> anyhow::Result<End> {
    let mut stdout = tokio::io::stdout();
    stdout
        .write_all(b"\x1b[H\x1b[2J")
        .await
        .context("cannot write to the terminal")?;
    stdout
        .flush()
        .await
        .context("cannot write to the terminal")?;
    let mut client = connection::connect(socket).await?;
    let (cols, rows) = size();
    client
        .request::<Attach>(TerminalParams { handle, cols, rows })
        .await?;
    let (mut from_clone, mut to_clone) = client.into_parts();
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
                Ok(0) | Err(_) => break Ok(End::Ended),
                Ok(read) => {
                    scanner.scan(&buffer[..read]);
                    let written = match stdout.write_all(&buffer[..read]).await {
                        Ok(()) => stdout.flush().await,
                        Err(error) => Err(error),
                    };
                    if let Err(error) = written {
                        break Err(anyhow::Error::from(error).context("cannot write to the terminal"));
                    }
                }
            },
            keys = typed.recv() => {
                let Some(keys) = keys else {
                    break Ok(End::Detached);
                };
                let detach = detach_at(&keys);
                let sent = to_clone.write_all(&keys[..detach.unwrap_or(keys.len())]).await;
                if detach.is_some() {
                    break Ok(End::Detached);
                }
                if sent.is_err() {
                    break Ok(End::Ended);
                }
            },
            _ = window.recv() => {
                let socket = socket.to_owned();
                tokio::spawn(resize(socket, handle));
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

/// Sends the clone the terminal's new size, on a connection of its own, as the first one carries raw bytes.
async fn resize(socket: PathBuf, handle: Handle) {
    let (cols, rows) = size();
    if let Ok(mut client) = connection::connect(&socket).await {
        let _ = client
            .request::<Resize>(TerminalParams { handle, cols, rows })
            .await;
    }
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
