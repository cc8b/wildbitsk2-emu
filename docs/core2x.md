# Core2x programming notes

Use `k2emu --core2x` or omit the selector. Use `--core1x` to reproduce
the original 6.3 MHz machine. `--cpu-2x` keeps the original FPGA features
and addresses at 12.6 MHz. On I/O page 0, read `$D6A7` and test bit 7 to
detect Core2x, as the [SuperBASIC banner](https://github.com/wildbitscomputing/superbasic/blob/main/source/modules/kernel/startup/bannerinfo.asm)
does. This also works when a legacy program uses the CPU speed override.

## Addressing

The [K2 memory map](https://f256wiki.wildbitscomputing.com/index.php/Memory_Management)
distinguishes CPU addresses from physical SRAM offsets. Core2x PGZ
segments, RAM snapshots, video pointers and VDMA use contiguous SRAM
from `$000000` through `$1FFFFF`. A program still starts with the MMU
active, with its entry in bank zero.

| Register | Effect on Core2x |
| --- | --- |
| `$0000` bit 7 | Enable edits to the table selected by bits 5–4. Bits 1–0 select the active table independently. |
| `$0002–$0003` | During editing, select the SRAM quarter for each of table 0's eight slots. Each slot uses two bits, starting with slot 0 in the low pair of `$0002`. Outside editing these addresses access RAM. |
| `$0008–$000F` | During editing, set the low eight bits of each slot's 8 KiB block number. |
| `$0000` bit 3 | Enable linear CPU access to SRAM. This bypasses SRAM slot translation. I/O and flash keep their own controls. |
| `$0001` bits 3, 1, 0 | Select I/O pages 0 through 5 using values `$00`, `$01`, `$02`, `$03`, `$08`, `$09`. Bit 2 disables the overlay at `$C000–$DFFF`. |
| `$0001` bits 4 and 5 | Bit 4 moves I/O to `$F00000–$F0BFFF`. Bit 5 moves flash to `$F80000–$FFFFFF`. No cartridge is installed. |
| `$0001` bit 6 | Select sprites 64–127 in the same register window as sprites 0–63. |

For example, a bare-metal 65816 program with an 8-bit accumulator can
read a PGZ segment loaded at `$080000` without moving the I/O window.

```asm
lda $00
ora #$08
sta $00
lda f:$080000
sta $0300
```

## Video and arithmetic

The following registers are on I/O page 0. With I/O moved, add the
offset from `$C000` to `$F00000`. The [Core2x short-form specification](https://github.com/Nitrobotics/Wildbits/blob/main/Docs/F256K2x_Cores_Core2x_ShortFormSpec_Aug7th.pdf)
lists the individual control bits.

* **Sprites** use `$D900–$DAFF`. Both banks render together, with lower
  sprite numbers taking priority. Bit 15 of each coordinate flips that
  axis. Enabling line drawing temporarily removes the upper 64 sprites.
* **Line drawing** uses bit 0 of `$D00A`. Set the color at `$D181`,
  X endpoints at `$D182–$D185` and Y endpoints at `$D186–$D187`.
  Write `$03`, `$07` or `$0B` to `$D180` for bitmap 0, 1 or 2.
  Bit 7 reports busy, reads at `$D182–$D183` return the queued pixel
  count, and bit 4 resets the queue.
* **Memory text** requires bit 6 of `$D001` and bit 0 of `$D300`.
  Set even SRAM bases at `$D304` and `$D308` for character/attribute
  and background/foreground pairs. Page 4 has two foreground palettes
  at `$C000` and `$C400` and two background palettes at `$C800` and
  `$CC00`, as used by [anim_memtext](https://github.com/jbaker8935/anim_memtext/blob/master/src/fao_lib.c).
  Page 5 holds four 8×8 or two 8×16 fonts. The window, image captures,
  `--text` and `--expect` follow the selected plane.
* **Word DMA** uses bit 6 of `$DF00` and the little-endian fill word
  at `$DF02–$DF03`. Bits 4 and 5 suppress the low and high byte writes.
  Lengths and row strides are in bytes. The emulator skips unaligned word
  transfers and leaves any trailing partial word untouched.
* **Floating point** uses `$DE80–$DE8F`. The emulator handles binary32 and
  signed fixed point with 12 fractional bits, multiply, divide, add,
  subtract, input and output selection, conversion and status flags.
  Writes to `$DE88–$DE8F` set inputs. Reads return the selected float
  and its fixed-point conversion.

## Verification and limits

`make test` exercises the bus and runs small guest programs through the CLI.
`make test-basic` uses the pinned firmware to check both hardware banners
and keyboard input. The renderer samples at frame end. Line FIFO timing is
approximate, DMA completes synchronously, and floating-point results are
available without pipeline latency. Check cycle-sensitive code on hardware.
