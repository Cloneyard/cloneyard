# cloneyard-holder

The holder of an interactive clone: what reads the output of the program on its PTY and, later, holds that PTY for the daemon.

## Scope

- `Scanner`: reads a program's output a piece at a time, so a sequence may be split anywhere, and finds the OSC 7501 status probe (`OSC 7501 ; ?`) and the reports about the program itself, those without an `id`, ended by `BEL` or `ST`, with `msg` and `title` decoded from base64.
- The private modes (`CSI ? n h` and `CSI ? n l`), each as the program last set them, with the sequence that sets a new terminal's modes the same way, and the kitty keyboard flags and `modifyOtherKeys` it turned on.

## Out of scope

- A screen model: a size change makes Claude Code repaint its whole viewport.
