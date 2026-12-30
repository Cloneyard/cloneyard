use std::fs;
use std::future::Future;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Context as _;
use cloneyard_api::NoError;
use cloneyard_rpc::{Connection, Error, HandlerError, Router, Upgrade};
use pty_process::{OwnedReadPty, OwnedWritePty};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixListener;
use tokio::process::Child;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};

use crate::protocol::{Attach, Hello, HelloResult, Paste, PasteParams, Resize, VERSION};
use crate::{Found, Report, Scanner, Size};

/// What answers the status probe: the terminal takes the program's reports.
const PROBE_ANSWER: &[u8] = b"\x1b]7501;?\x1b\\";

const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// How long a paste waits before its Enter, so the program takes the Enter as a key and not as part of the paste.
const ENTER_AFTER_PASTE: Duration = Duration::from_millis(400);

/// How long a nudge keeps the terminal a row shorter; Claude Code repaints nothing when both changes come at once.
const NUDGE: Duration = Duration::from_millis(100);

/// How long a program may be silent after its first status probe before it counts as waiting at a dialog; Claude Code took up to 1.3 s with four starts on one core.
const SILENCE: Duration = Duration::from_secs(3);

/// How long the holder reads what the program printed last once it has ended.
const DRAIN: Duration = Duration::from_secs(1);

/// How long the attached clients have to take the last output once the program has ended.
const FAREWELL: Duration = Duration::from_secs(1);

/// How many pieces of output an attached client may fall behind before the holder drops it.
const BACKLOG: usize = 256;

/// A program on a PTY of its own, with a Unix socket that serves the protocol.
pub struct Holder {
    listener: UnixListener,
    socket: PathBuf,
    child: Child,
    group: Pid,
    reader: OwnedReadPty,
    shared: Arc<Shared>,
    exit: Option<PathBuf>,
    silence: Duration,
}

struct Shared {
    input: tokio::sync::Mutex<Input>,
    output: Mutex<Output>,
}

struct Input {
    pty: OwnedWritePty,
    size: Size,
}

struct Output {
    scanner: Scanner,
    clients: Vec<mpsc::Sender<Arc<[u8]>>>,
}

impl Holder {
    /// Listens on `socket`, where a socket left by an earlier holder is replaced, and starts `program` on a new PTY of `size`, as its controlling terminal and in a session of its own, with no descriptor of this process but its standard ones.
    ///
    /// # Errors
    ///
    /// When the PTY, the socket or the program can't be set up.
    pub fn start(socket: &Path, size: Size, program: Command) -> anyhow::Result<Self> {
        close_fds::set_fds_cloexec(3, &[]);
        let (pty, pts) = pty_process::open().context("cannot open a PTY")?;
        pty.resize(size.into())
            .context("cannot set the size of the PTY")?;
        match fs::remove_file(socket) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", socket.display()));
            }
        }
        let listener = UnixListener::bind(socket)
            .with_context(|| format!("cannot listen on {}", socket.display()))?;
        let name = program.get_program().to_string_lossy().into_owned();
        let started = pty_process::Command::from(tokio::process::Command::from(program))
            .spawn(pts)
            .with_context(|| format!("cannot start {name}"))
            .and_then(|child| {
                let group = child
                    .id()
                    .and_then(|pid| i32::try_from(pid).ok())
                    .and_then(Pid::from_raw)
                    .with_context(|| format!("{name} ended at once"))?;
                Ok((child, group))
            });
        let (child, group) = match started {
            Ok(started) => started,
            Err(error) => {
                let _ = fs::remove_file(socket);
                return Err(error);
            }
        };
        let (reader, writer) = pty.into_split();
        Ok(Self {
            listener,
            socket: socket.to_owned(),
            child,
            group,
            reader,
            shared: Arc::new(Shared {
                input: tokio::sync::Mutex::new(Input { pty: writer, size }),
                output: Mutex::new(Output {
                    scanner: Scanner::new(),
                    clients: Vec::new(),
                }),
            }),
            exit: None,
            silence: SILENCE,
        })
    }

    /// Leaves the program's exit code in `file` once it has ended, before the socket goes, so whoever finds no socket finds the code.
    #[must_use]
    pub fn exit_code_in(self, file: PathBuf) -> Self {
        Self {
            exit: Some(file),
            ..self
        }
    }

    /// Serves the socket and hands each report the program makes about itself to `sink`, in order, after [`Report::at_dialog`] when none follows its first status probe within 3 s, until the program has ended and its output is drained; then removes the socket and gives how the program ended. Once `terminate` completes, the program's process group gets SIGTERM.
    ///
    /// # Errors
    ///
    /// When the holder can't wait for the program.
    pub async fn serve(
        self,
        sink: impl FnMut(&Report) + Send + 'static,
        terminate: impl Future<Output = ()>,
    ) -> anyhow::Result<ExitStatus> {
        let Self {
            listener,
            socket,
            mut child,
            group,
            reader,
            shared,
            exit,
            silence,
        } = self;
        let router = Arc::new(router(&shared));
        let mut reading = tokio::spawn(read(reader, Arc::clone(&shared), silence, sink));
        let mut connections = JoinSet::new();
        let mut terminate = pin!(terminate);
        let mut terminated = false;
        let status = loop {
            tokio::select! {
                status = child.wait() => break status,
                () = &mut terminate, if !terminated => {
                    terminated = true;
                    signal(group, Signal::TERM);
                }
                accepted = listener.accept() => {
                    if let Ok((stream, _)) = accepted {
                        let router = Arc::clone(&router);
                        connections.spawn(async move {
                            let (reader, writer) = stream.into_split();
                            let _ = cloneyard_rpc::serve(&router, reader, writer).await;
                        });
                    }
                }
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
            }
        };
        if tokio::time::timeout(DRAIN, &mut reading).await.is_err() {
            reading.abort();
        }
        if let (Some(file), Ok(status)) = (&exit, &status) {
            leave(file, exit_code(*status));
        }
        drop(listener);
        let _ = fs::remove_file(&socket);
        shared.output().clients.clear();
        let _ = tokio::time::timeout(FAREWELL, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        connections.shutdown().await;
        status.context("cannot wait for the program")
    }
}

/// The exit code of a process that ended with `status`, or 128 and the signal for one a signal ended, as a shell gives it.
#[must_use]
pub fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or_default())
}

/// Writes `code` into `file` through a temporary file next to it, so a reader never finds half of it.
fn leave(file: &Path, code: i32) {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let temporary = file.with_file_name(format!(".{name}.tmp"));
    let written =
        fs::write(&temporary, format!("{code}\n")).and_then(|()| fs::rename(&temporary, file));
    if let Err(error) = written {
        eprintln!("cannot write {}: {error}", file.display());
    }
}

fn signal(group: Pid, signal: Signal) {
    match kill_process_group(group, signal) {
        Ok(()) | Err(Errno::SRCH) => {}
        Err(error) => eprintln!("cannot signal the program: {error}"),
    }
}

fn router(shared: &Arc<Shared>) -> Router {
    Router::new()
        .handle::<Hello>(|()| async { Ok(HelloResult { protocol: VERSION }) })
        .handle::<Paste>({
            let shared = Arc::clone(shared);
            move |PasteParams { text }| {
                let shared = Arc::clone(&shared);
                async move { shared.paste(&text).await.map_err(failed) }
            }
        })
        .handle::<Resize>({
            let shared = Arc::clone(shared);
            move |size| {
                let shared = Arc::clone(&shared);
                async move { shared.resize(size).await.map_err(failed) }
            }
        })
        .upgrade::<Attach>({
            let shared = Arc::clone(shared);
            move |size| {
                let shared = Arc::clone(&shared);
                async move {
                    Ok((
                        (),
                        Upgrade::new(move |connection| attach(shared, size, connection)),
                    ))
                }
            }
        })
}

fn failed(error: impl std::fmt::Display) -> HandlerError<NoError> {
    HandlerError::Rpc(Error::internal(error))
}

impl Shared {
    fn output(&self) -> MutexGuard<'_, Output> {
        self.output.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.input.lock().await.pty.write_all(bytes).await
    }

    /// Types `text` as a bracketed paste, without anything in it that would end the paste early, and presses Enter.
    async fn paste(&self, text: &str) -> io::Result<()> {
        let mut text = text.to_owned();
        while text.contains(PASTE_END) {
            text = text.replace(PASTE_END, "");
        }
        self.write(format!("{PASTE_START}{text}{PASTE_END}").as_bytes())
            .await?;
        tokio::time::sleep(ENTER_AFTER_PASTE).await;
        self.write(b"\r").await
    }

    async fn resize(&self, size: Size) -> anyhow::Result<()> {
        let mut input = self.input.lock().await;
        if input.size != size {
            input
                .pty
                .resize(size.into())
                .context("cannot resize the PTY")?;
            input.size = size;
        }
        Ok(())
    }

    /// Gives the terminal `size`, or, when it has that size already, a row less for a moment, as only a change of size makes the program repaint.
    async fn repaint_at(&self, size: Size) -> anyhow::Result<()> {
        {
            let mut input = self.input.lock().await;
            if input.size != size {
                input
                    .pty
                    .resize(size.into())
                    .context("cannot resize the PTY")?;
                input.size = size;
                return Ok(());
            }
            let rows = if size.rows > 1 {
                size.rows - 1
            } else {
                size.rows + 1
            };
            input
                .pty
                .resize(Size { rows, ..size }.into())
                .context("cannot resize the PTY")?;
        }
        tokio::time::sleep(NUDGE).await;
        let input = self.input.lock().await;
        input
            .pty
            .resize(input.size.into())
            .context("cannot resize the PTY")?;
        Ok(())
    }
}

/// Reads the program's output until the PTY closes: answers the status probe, hands the reports to `sink`, after one of its own when none follows the first probe within `silence`, and sends each piece to the attached clients, dropping one that falls behind.
async fn read(
    mut reader: OwnedReadPty,
    shared: Arc<Shared>,
    silence: Duration,
    mut sink: impl FnMut(&Report),
) {
    let mut buffer = vec![0; 64 * 1024];
    let mut reported = false;
    let mut dialog_at: Option<Instant> = None;
    loop {
        let read = tokio::select! {
            biased;
            read = reader.read(&mut buffer) => read,
            () = sleep_until(dialog_at.unwrap_or_else(Instant::now)), if dialog_at.is_some() => {
                dialog_at = None;
                reported = true;
                sink(&Report::at_dialog());
                continue;
            }
        };
        let read = match read {
            // The PTY gives EIO once the program and everything it started have closed it.
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        let piece: Arc<[u8]> = Arc::from(&buffer[..read]);
        let found = {
            let mut output = shared.output();
            let found = output.scanner.scan(&piece);
            output
                .clients
                .retain(|client| client.try_send(Arc::clone(&piece)).is_ok());
            found
        };
        for found in found {
            match found {
                Found::Probe => {
                    let _ = shared.write(PROBE_ANSWER).await;
                    if !reported {
                        dialog_at.get_or_insert_with(|| Instant::now() + silence);
                    }
                }
                Found::Report(report) => {
                    dialog_at = None;
                    reported = true;
                    sink(&report);
                }
            }
        }
    }
}

/// Carries the terminal's bytes between a client and the program, after the modes the program set and a repaint at the client's size, until either side closes.
async fn attach(shared: Arc<Shared>, size: Size, connection: Connection) {
    let Connection {
        mut reader,
        mut writer,
    } = connection;
    let (sender, mut receiver) = mpsc::channel(BACKLOG);
    let modes = {
        let mut output = shared.output();
        output.clients.push(sender);
        output.scanner.replay()
    };
    if writer.write_all(&modes).await.is_err() {
        return;
    }
    if let Err(error) = shared.repaint_at(size).await {
        eprintln!("{error:#}");
    }
    let mut buffer = vec![0; 16 * 1024];
    loop {
        tokio::select! {
            piece = receiver.recv() => match piece {
                Some(piece) => {
                    if writer.write_all(&piece).await.is_err() {
                        break;
                    }
                }
                None => break,
            },
            read = reader.read(&mut buffer) => match read {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if shared.write(&buffer[..read]).await.is_err() {
                        break;
                    }
                }
            },
        }
    }
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitStatus};
    use std::sync::{Mutex, PoisonError};
    use std::time::Duration;

    use tempfile::TempDir;
    use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::sync::{mpsc, oneshot};
    use tokio::task::JoinHandle;

    use super::{Holder, SILENCE, exit_code};
    use crate::{Report, Size, connect};

    const SIZE: Size = Size { cols: 80, rows: 24 };

    struct Running {
        socket: PathBuf,
        reports: mpsc::UnboundedReceiver<Report>,
        terminate: Option<oneshot::Sender<()>>,
        task: JoinHandle<anyhow::Result<ExitStatus>>,
    }

    impl Running {
        async fn ended(self) -> ExitStatus {
            tokio::time::timeout(Duration::from_secs(10), self.task)
                .await
                .expect("the holder did not end")
                .unwrap()
                .unwrap()
        }

        async fn report(&mut self) -> Report {
            tokio::time::timeout(Duration::from_secs(10), self.reports.recv())
                .await
                .expect("no report")
                .expect("the holder ended")
        }
    }

    /// Held while a test starts a holder: a PTY that pty-process opens gets close-on-exec only after the open, so a start in another thread could leak it into its program.
    static STARTING: Mutex<()> = Mutex::new(());

    /// A holder of `sh -c script`, with `$DIR` set to `dir`.
    fn hold(dir: &TempDir, script: &str) -> Running {
        hold_with(dir, script, SILENCE)
    }

    fn hold_with(dir: &TempDir, script: &str, silence: Duration) -> Running {
        let socket = dir.path().join("holder.sock");
        let mut sh = Command::new("sh");
        sh.arg("-c").arg(script).env("DIR", dir.path());
        let holder = {
            let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
            Holder {
                silence,
                ..Holder::start(&socket, SIZE, sh).unwrap()
            }
        };
        let (reported, reports) = mpsc::unbounded_channel();
        let (terminate, terminated) = oneshot::channel::<()>();
        let task = tokio::spawn(holder.serve(
            move |report| {
                let _ = reported.send(report.clone());
            },
            async {
                let _ = terminated.await;
            },
        ));
        Running {
            socket,
            reports,
            terminate: Some(terminate),
            task,
        }
    }

    /// What `path` holds, once it holds something.
    async fn wait_for(path: &Path) -> String {
        for _ in 0..1000 {
            if let Ok(text) = std::fs::read_to_string(path)
                && !text.is_empty()
            {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {}", path.display());
    }

    /// Reads `stream` until what it gave contains `text`.
    async fn read_until(stream: &mut (impl AsyncRead + Unpin), text: &str) -> Vec<u8> {
        let mut read = Vec::new();
        let mut buffer = [0; 4096];
        tokio::time::timeout(Duration::from_secs(10), async {
            while !String::from_utf8_lossy(&read).contains(text) {
                let n = stream.read(&mut buffer).await.unwrap();
                assert!(n > 0, "the stream ended before {text:?}: {read:?}");
                read.extend_from_slice(&buffer[..n]);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {text:?} in {:?}", String::from_utf8_lossy(&read)));
        read
    }

    fn report(fields: &[(&str, &str)]) -> Report {
        Report(
            fields
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        )
    }

    #[tokio::test]
    async fn answers_the_status_probe() {
        let dir = TempDir::new().unwrap();
        let running = hold(
            &dir,
            r#"stty -icanon -echo min 1
printf '\033]7501;?\007'
dd bs=1 count=10 of="$DIR/answer" 2> /dev/null"#,
        );

        running.ended().await;

        assert_eq!(
            std::fs::read(dir.path().join("answer")).unwrap(),
            b"\x1b]7501;?\x1b\\"
        );
    }

    #[tokio::test]
    async fn hands_the_reports_of_the_program_to_the_sink_in_order() {
        let dir = TempDir::new().unwrap();
        let mut running = hold(
            &dir,
            r"printf '\033]7501;state=working:app=claude-code\007'
printf '\033]7501;state=working:id=task\007\033]7501;state=blocked:kind=permission:msg=aGk=\033\\'
printf '\033]7501;state=idle\007'",
        );

        let reports = [
            running.report().await,
            running.report().await,
            running.report().await,
        ];

        assert_eq!(
            reports,
            [
                report(&[("state", "working"), ("app", "claude-code")]),
                report(&[("state", "blocked"), ("kind", "permission"), ("msg", "hi")]),
                report(&[("state", "idle")]),
            ]
        );
        running.ended().await;
    }

    #[tokio::test]
    async fn a_program_that_probes_and_stays_silent_is_blocked_once_until_its_first_report() {
        let dir = TempDir::new().unwrap();
        let mut running = hold_with(
            &dir,
            r#"printf '\033]7501;?\007\033]7501;?\007'
while [ ! -e "$DIR/answer" ]; do sleep 0.02; done
printf '\033]7501;?\007'
sleep 0.3
printf '\033]7501;state=idle\007'"#,
            Duration::from_millis(50),
        );

        let waiting = running.report().await;
        std::fs::write(dir.path().join("answer"), "").unwrap();
        let answered = running.report().await;

        assert_eq!(
            [waiting, answered],
            [
                report(&[("state", "blocked"), ("kind", "startup")]),
                report(&[("state", "idle")]),
            ]
        );
        running.ended().await;
    }

    #[tokio::test]
    async fn a_program_that_reports_after_its_probe_or_never_probes_may_be_silent() {
        for (script, reports) in [
            (
                r"printf '\033]7501;?\007\033]7501;state=working\007'; sleep 0.3",
                vec![report(&[("state", "working")])],
            ),
            ("sleep 0.3", Vec::new()),
        ] {
            let dir = TempDir::new().unwrap();
            let mut running = hold_with(&dir, script, Duration::from_millis(50));

            let mut reported = Vec::new();
            while let Some(report) = running.reports.recv().await {
                reported.push(report);
            }

            assert_eq!(reported, reports, "{script}");
            running.ended().await;
        }
    }

    #[tokio::test]
    async fn a_paste_arrives_bracketed_without_an_early_end_and_with_enter_after_it() {
        let dir = TempDir::new().unwrap();
        let running = hold(
            &dir,
            r#"IFS= read -r line; printf '%s' "$line" > "$DIR/line""#,
        );

        connect(&running.socket)
            .await
            .unwrap()
            .paste("Say\x1b[201~ pong")
            .await
            .unwrap();

        assert_eq!(
            wait_for(&dir.path().join("line")).await,
            "\x1b[200~Say pong\x1b[201~"
        );
        running.ended().await;
    }

    #[tokio::test]
    async fn a_resize_changes_the_size_of_the_terminal_and_sends_sigwinch() {
        let dir = TempDir::new().unwrap();
        let mut running = hold(
            &dir,
            r#"trap 'stty size > "$DIR/size"' WINCH
stty size > "$DIR/first"
echo > "$DIR/ready"
while :; do sleep 0.02; done"#,
        );
        wait_for(&dir.path().join("ready")).await;

        connect(&running.socket)
            .await
            .unwrap()
            .resize(Size {
                cols: 100,
                rows: 30,
            })
            .await
            .unwrap();

        assert_eq!(wait_for(&dir.path().join("first")).await, "24 80\n");
        assert_eq!(wait_for(&dir.path().join("size")).await, "30 100\n");
        running.terminate.take().unwrap().send(()).unwrap();
        running.ended().await;
    }

    #[tokio::test]
    async fn an_attached_client_gets_the_modes_first_then_the_output_and_its_input_reaches_the_program()
     {
        let dir = TempDir::new().unwrap();
        let mut running = hold(
            &dir,
            r#"printf '\033[?2004h\033[?25l\033]7501;state=idle\007'
IFS= read -r line
printf 'got:%s\n' "$line""#,
        );
        running.report().await;

        let (mut reader, mut writer) = connect(&running.socket)
            .await
            .unwrap()
            .attach(SIZE)
            .await
            .unwrap();
        writer.write_all(b"hello\r").await.unwrap();
        let read = read_until(&mut reader, "got:hello").await;

        assert!(
            read.starts_with(b"\x1b[?2004h\x1b[?25l"),
            "{:?}",
            String::from_utf8_lossy(&read)
        );
        running.ended().await;
    }

    #[tokio::test]
    async fn an_attach_at_the_same_size_is_a_row_less_for_a_moment_and_at_another_size_takes_it() {
        let dir = TempDir::new().unwrap();
        let mut running = hold(
            &dir,
            r#"trap 'stty size >> "$DIR/sizes"' WINCH
echo > "$DIR/ready"
while :; do sleep 0.01; done"#,
        );
        wait_for(&dir.path().join("ready")).await;
        let sizes = dir.path().join("sizes");

        let same = connect(&running.socket)
            .await
            .unwrap()
            .attach(SIZE)
            .await
            .unwrap();
        for _ in 0..1000 {
            if std::fs::read_to_string(&sizes).is_ok_and(|sizes| sizes.lines().count() == 2) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let nudged = std::fs::read_to_string(&sizes).unwrap();
        std::fs::remove_file(&sizes).unwrap();
        let other = connect(&running.socket)
            .await
            .unwrap()
            .attach(Size {
                cols: 100,
                rows: 30,
            })
            .await
            .unwrap();

        assert_eq!(nudged, "23 80\n24 80\n");
        assert_eq!(wait_for(&sizes).await, "30 100\n");
        drop((same, other));
        running.terminate.take().unwrap().send(()).unwrap();
        running.ended().await;
    }

    #[tokio::test]
    async fn two_attached_clients_both_get_the_output_and_see_it_end() {
        let dir = TempDir::new().unwrap();
        let running = hold(
            &dir,
            r#"while [ ! -e "$DIR/go" ]; do sleep 0.02; done
echo from-the-program"#,
        );
        let mut streams = Vec::new();
        for _ in 0..2 {
            let stream = connect(&running.socket)
                .await
                .unwrap()
                .attach(SIZE)
                .await
                .unwrap();
            streams.push(stream);
        }

        std::fs::write(dir.path().join("go"), "").unwrap();

        for (reader, _) in &mut streams {
            read_until(reader, "from-the-program").await;
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).await.unwrap();
        }
        running.ended().await;
    }

    #[tokio::test]
    async fn the_program_has_only_its_standard_descriptors_a_controlling_terminal_and_a_session_of_its_own()
     {
        let dir = TempDir::new().unwrap();
        let running = hold(
            &dir,
            // A redirection of `exec` replaces stdout, where any other one keeps a copy on fd 10.
            r#"exec > "$DIR/fds"; ls /proc/$$/fd; exec > "$DIR/stat"; cat /proc/$$/stat"#,
        );

        running.ended().await;

        let stat = std::fs::read_to_string(dir.path().join("stat")).unwrap();
        let pid = stat.split_whitespace().next().unwrap();
        let fields: Vec<&str> = stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .collect();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("fds")).unwrap(),
            "0\n1\n2\n"
        );
        assert_eq!(fields[3], pid, "the session: {stat}");
        assert_ne!(fields[4], "0", "the controlling terminal: {stat}");
    }

    #[tokio::test]
    async fn terminate_sends_sigterm_to_the_program_and_the_holder_gives_its_code() {
        let dir = TempDir::new().unwrap();
        let mut running = hold(
            &dir,
            r#"trap 'exit 7' TERM; echo > "$DIR/ready"; while :; do sleep 0.02; done"#,
        );
        wait_for(&dir.path().join("ready")).await;

        running.terminate.take().unwrap().send(()).unwrap();

        assert_eq!(exit_code(running.ended().await), 7);
    }

    #[tokio::test]
    async fn the_holder_gives_the_code_of_the_program_or_128_and_its_signal_and_removes_its_socket()
    {
        let mut codes = Vec::new();
        for script in ["exit 3", "kill -KILL $$"] {
            let dir = TempDir::new().unwrap();
            let running = hold(&dir, script);
            let socket = running.socket.clone();

            codes.push(exit_code(running.ended().await));

            assert!(!socket.exists());
        }

        assert_eq!(codes, [3, 137]);
    }

    #[tokio::test]
    async fn the_exit_code_is_in_its_file_before_the_socket_goes() {
        let dir = TempDir::new().unwrap();
        let exit = dir.path().join("holder.exit");
        let socket = dir.path().join("holder.sock");
        let mut sh = Command::new("sh");
        sh.arg("-c")
            .arg(r#"while [ ! -e "$DIR/go" ]; do sleep 0.01; done; exit 3"#)
            .env("DIR", dir.path());
        let holder = {
            let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
            Holder::start(&socket, SIZE, sh).unwrap()
        };
        let task = tokio::spawn(
            holder
                .exit_code_in(exit.clone())
                .serve(|_| {}, std::future::pending()),
        );
        std::fs::write(dir.path().join("go"), "").unwrap();

        let found = tokio::task::spawn_blocking(move || {
            while socket.exists() {
                std::hint::spin_loop();
            }
            std::fs::read_to_string(&exit).ok()
        })
        .await
        .unwrap();

        assert_eq!(found.as_deref(), Some("3\n"));
        assert_eq!(exit_code(task.await.unwrap().unwrap()), 3);
    }

    #[test]
    fn a_program_that_does_not_start_names_itself_and_leaves_no_socket() {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("holder.sock");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let error = runtime.block_on(async {
            Holder::start(&socket, SIZE, Command::new("/nonexistent/claude"))
                .err()
                .unwrap()
        });

        assert!(
            format!("{error:#}").starts_with("cannot start /nonexistent/claude: "),
            "{error:#}"
        );
        assert!(!socket.exists());
    }
}
