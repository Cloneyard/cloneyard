# cloneyard-holder

The holder of an interactive clone: a PTY with the clone's program on it, which outlives every terminal that attaches to it, and the daemon's side of its socket.

## Scope

- `Scanner`: reads a program's output a piece at a time, so a sequence may be split anywhere, and finds the OSC 7501 status probe (`OSC 7501 ; ?`) and the reports about the program itself, those without an `id`, ended by `BEL` or `ST`, with `msg` and `title` decoded from base64.
- The private modes (`CSI ? n h` and `CSI ? n l`), each as the program last set them, with the sequence that sets a new terminal's modes the same way, and the kitty keyboard flags and `modifyOtherKeys` it turned on.
- `Holder`: opens a PTY of a given size and starts the program on it, as its controlling terminal and in a session of its own, with no descriptor but 0 to 2, and listens on a Unix socket. It answers the status probe and no other query, hands each report to a sink in order, after a `blocked` with `kind=startup` of its own when none follows the first probe within 3 s, and reads the PTY whether a terminal is attached or not. Once told to, it sends SIGTERM to the program's process group; once the program has ended and its output is drained, it leaves the program's exit code in a file when given one, through a temporary file, then removes the socket and gives how the program ended, which `exit_code` turns into a shell's code.
- The socket serves JSON-RPC 2.0 through `cloneyard-rpc`, with the methods in `protocol`: `hello` with the protocol's version, 1, of the range `SUPPORTED` that a client speaks; `paste`, a bracketed paste without any `ESC [ 201 ~` in it, then Enter 400 ms later; `resize`; and `attach`, after whose response the connection carries the terminal's raw bytes both ways. An attached client gets the modes first, then the terminal's size, or a row less for 100 ms when the size is the same, since only a change of size makes Claude Code repaint; every attached client gets all the output, and one that falls behind is dropped.
- `connect`: the daemon's side of the socket, which gives the holder's pid from the socket's peer credentials, tells a holder of a version outside `SUPPORTED`, with that version, from one that doesn't greet, and pastes, resizes or attaches.
- `command`: `<exe> holder --socket … --spool … --exit … --cols … --rows … -- <program>` for a command, with its environment and directory.

## Out of scope

- A screen model: a size change makes Claude Code repaint its whole viewport, and scrollback stays with the terminal that saw it.
- Where the reports go, which `cy holder` decides: the clone's spool.
- Answers to the terminal queries other than the status probe, which an attached terminal gives itself.
