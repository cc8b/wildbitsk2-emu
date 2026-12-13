# Compare every frame

Use `--rgb-frames --frames N` to pipe video directly into a replay checker.
The emulator renders after each refresh, including the first, and writes
one complete frame to standard output. The run summary goes to standard
error. A run with zero refreshes produces an empty stream.

Each frame contains **921,600 bytes**. Pixels are packed RGB24 with an
8-bit red, green and blue value in that order. Read left to right, then
top to bottom. There are no headers, separators or padding. The default
size is 640 × 480. [Turning the monitor](rotate.md) changes it to 480 × 640.

This example prints one checksum per frame while keeping only a single
frame in memory. Save `input.keys` using the [replay format](keys.md).

```sh
target/release/k2emu demo.pgz --frames 60 --keys input.keys --rgb-frames |
  python3 -c '
import hashlib, sys
for n in range(60):
    frame = sys.stdin.buffer.read(921600)
    if len(frame) != 921600:
        sys.exit(f"Short frame {n}")
    print(n, hashlib.sha256(frame).hexdigest())
'
```

Use `--png FILE` alongside the stream to keep the final screen.
`--expect TEXT` can still check guest text memory. The simulator rejects
`--text` and `--check-basic` because those modes also write to standard output.
