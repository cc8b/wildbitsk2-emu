# Compare every frame

Use `--rgb-frames --frames N` to pipe video directly into a replay checker.
The emulator renders after each refresh, including the first, and writes
one complete frame to standard output. The run summary goes to standard
error. A run with zero refreshes produces an empty stream.

By default each frame contains **921,600 bytes**. Pixels are packed RGB24 with an
8-bit red, green and blue value in that order. Read left to right, then
top to bottom. There are no headers, separators or padding. The default
size is 640 × 480. [Turning the monitor](rotate.md) changes it to 480 × 640.
With `--crop-200` each frame contains **768,000 bytes** at 640 × 400
or 400 × 640 when rotated. Adjust the frame size in the example accordingly.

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

## Measure game updates independently of drawing

With `--ram-frames START:LEN`, each record contains LEN bytes of physical
SRAM beginning at START, sampled after one refresh. Both values are decimal.
Use the same addresses as the DMA controller and PGZ loader. On the default
`--core2x`, a range can span any part of the 2 MiB of SRAM, from byte 0
through 2097151 inclusive. For example, `--ram-frames 524287:2` reads the
last byte of the first 512 KiB and the first byte of the next.

With `--core1x` or `--cpu-2x`, a range must fit in one of four 512 KiB
windows beginning at 0, 2097152, 4194304 or 6291456. The core flag can
appear before or after `--ram-frames`. For a CPU address in bank zero,
check the MMU mapping before choosing the physical address. The emulator
reads memory directly, so observing a byte cannot acknowledge an interrupt
or consume a key.

For a routine that increments a byte at physical address 768 once per
update, the command below measures the number of updates over 60 refresh
intervals. It uses 61 observations to include both endpoints and allows
the byte to wrap. This assumes fewer than 256 updates between observations.

```sh
target/release/k2emu demo.pgz --frames 61 --ram-frames 768:1 |
  python3 -c '
import sys
counter = sys.stdin.buffer.read()
if len(counter) != 61:
    sys.exit("Incomplete replay")
print(sum((b - a) % 256 for a, b in zip(counter, counter[1:])))
'
```

The stream has no header or padding. The summary goes to standard error.
Use `--keys`, `--wav` and `--png` to compare state with input, sound and the
last screen in one replay. The RAM stream needs standard output to itself.
Run a second replay for `--rgb-frames`, `--text` or `--check-basic`.
