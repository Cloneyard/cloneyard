# cloneyard-os

What more than one of Cloneyard's crates needs of processes and files, so a fix to it reaches all of them.

## Scope

- `wrap`: puts a command behind another one, after `--`, with its arguments, environment and directory.
- `read_regular`: reads a file that a clone can write, which has to be a regular one of at most a given size and no link.
- `pid`: a pid as `std` and `tokio` give it, a `u32`, as the `Pid` that `rustix` takes.

## Out of scope

- What only one crate needs, which stays in that crate.
