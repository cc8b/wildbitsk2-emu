# Portrait monitors

Use `--rotate right` for a monitor turned 90° clockwise or `--rotate left`
for a monitor turned counterclockwise. The window and saved PNG both use
480 × 640 pixels. With no rotation they use 640 × 480.

```sh
target/release/k2emu demo.pgz --rotate right
target/release/k2emu demo.pgz --rotate right --frames 60 --png portrait.png
```

For a 320 × 200 program, use `--crop-200` to show 640 × 400 active dots
or 400 × 640 when rotated. Cropping precedes rotation and applies to
the monitor and image outputs. The K2 still draws the complete raster.
Keyboard directions keep their original meanings. The `--text` and
`--expect` options still read rows in guest memory order.
