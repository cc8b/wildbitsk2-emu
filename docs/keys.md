# Replay keyboard input

Use `--keys FILE` with `--frames N` to send key presses and releases
through the same PS/2 controller as the live window. For example, save
this sequence in `input.keys` to hold Right while tapping Space.

```text
0 5 down
1 5 up
3 Right down
6 Space down
7 Space up
8 Right up  # Stop moving
```

```sh
target/release/k2emu demo.pgz --frames 9 --keys input.keys --png final.png
```

Each line contains a decimal frame number, a key name and either
`down` or `up`. List events in chronological order. Blank lines and
comments beginning with `#` are ignored. Key names are case-insensitive.

- Use `0` through `9`, `A` through `Z`, `Left`, `Right`, `Up`, `Down`,
  `Space`, `Enter`, `Escape`, `Backspace`, `Tab`, `LeftShift`, `RightShift`,
  `LeftCtrl` or `RightCtrl`.
- The emulator sends every listed transition immediately before that
  frame, in file order. A held key produces no automatic repeats. The
  guest receives the usual make and break codes and tracks held keys.
- Frame 0 is the first requested refresh. With `--check-basic`, frame 0
  follows the built-in boot and typing test.
- A run of N frames consumes events for frames 0 through N − 1. The
  emulator validates the whole file before starting. Reuse one file with
  different frame counts to compare checkpoints.
