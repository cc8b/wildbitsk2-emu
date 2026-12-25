# PS/2 mouse input

The window samples the left and right buttons and pointer once per display
update. It tracks the active bitmap in 320 × 200 and 320 × 240 modes, even
when resizing or [turning the monitor](rotate.md). The guest draws the
cursor. Moving into a letterbox bar or leaving the active window restores
the host pointer and releases both guest buttons.

## Replay a drag

Save the following as `input.mouse` to drag the left button across three
points and then right-click the endpoint.

```text
12 40 50 0   # Move
13 40 50 1   # Press
14 50 60 1
15 60 70 1
16 60 70 0   # Release
18 60 70 2
19 60 70 0
```

```sh
target/release/k2emu demo.pgz --frames 24 --mouse input.mouse --png after.png
```

Each line contains four decimal numbers in `FRAME X Y BUTTONS` order.
Frame numbers start at zero. Use X from 0 to 319 and Y from 0 to 199
in unrotated guest coordinates, starting at the top left. With
`--crop-200` the first row of a 60 Hz viewport is raster line 20, just
like a click at the top of the cropped window. Button masks
are 0 for neither, 1 for left, 2 for right and 3 for both. A sample
holds until the next one. List samples chronologically. Equal-frame
samples keep file order. Blank lines and `#` comments are ignored.

Combine `--mouse` and [`--keys`](keys.md) to drive both devices before
each frame. Input goes through the same controller as in the window.
Before reporting starts, the mouse remembers the latest position and
button state. Schedule complete clicks after the guest enables reports.

## Guest interface

Start the guest cursor at (160, 100) and use one count per bitmap pixel.
The [F256 controller](https://raw.githubusercontent.com/pweingar/C256jrManual/main/tex/f256jr_ref.pdf#page=78)
on I/O page zero uses a shared command register and independent input queues.

1. To enable motion reports, write `$F4` to `$D641`, then pulse `$D640`
   from `$08` to zero. Bit 5 of `$D644` signals successful transmission.
2. A clear bit 1 in `$D644` means the mouse queue has a byte. Read `$D643`
   to consume the `$FA` reply. Group 0 IRQ bit 3 also signals pending data.
3. Read each [three-byte packet](https://wiki.osdev.org/PS/2_Mouse) in
   order. The first byte has bit 3 set, left and right in bits 0 and 1,
   and X and Y sign bits in bits 4 and 5. Add the signed second byte to X
   and subtract the signed third byte from Y. Large moves arrive as
   several packets. Drain the queue before painting each refresh.

A `$20` pulse on `$D640` clears only the mouse input queue. The mouse
starts with reporting disabled. It handles reset, device ID, enable,
disable, defaults, stream mode and 1:1 scaling. It accepts sample rate
and resolution setup while keeping display-driven sampling and fixed
pixel units. Wheel packets, remote mode and acceleration are unsupported.
