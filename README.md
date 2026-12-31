# debug198x-dap

A debugger for vintage programs, inside your editor. Set a breakpoint on a line of Z80 source, stop there, step, and read the registers and your own named values.

It speaks the [Debug Adapter Protocol](https://microsoft.github.io/debug-adapter-protocol/), so it works with any editor that does. It runs the program in [Emu198x](https://github.com/emu198x/emu198x), and finds your source lines in the `.debug198x` file that [Asm198x](https://github.com/asm198x/asm198x) writes.

## What this version does

It debugs programs for the 48K ZX Spectrum:

- **Breakpoints** on source lines. One on a line with no code, such as a label, moves to the next line that has some.
- **Step over, into and out**, pause and continue. Calls into the ROM, `LDIR` and `HALT` are one step each. Interrupts run without showing.
- **Registers, flags and named values**, and any name in the source as a watch or on hover. Add `:word` for two bytes, as in `score:word`.

It does not yet have:

- **A picture or sound.** The emulator runs without a window, so you steer with a list of key presses.
- **Other machines**, or paged memory.
- **Changing** memory or registers, or conditional breakpoints.
- **A full call stack.** It shows only where the program is now.

If a minute of play passes without a stop, it pauses.

## Set it up

You need [Rust](https://rustup.rs), `emu198x-spectrum` v0.78.0 or later, and your own 48K ROM.

    cargo install --git https://github.com/debug198x/dap

An editor starts `debug198x-dap` and sends these settings with its `launch` request:

| Setting | What it is |
| --- | --- |
| `emulator` | The path to `emu198x-spectrum` |
| `machine` | `spectrum_issue2_48k` or `spectrum_issue3_48k` |
| `rom` | The path to your ROM. Leave it out to use the emulator's own ROM folder |
| `snapshot` | The program in memory, as a `.sna`, `.z80` or `.szx` file |
| `symbols` | The `.debug198x` file from the same build |
| `sourceRoot` | The folder that the source file names start from |
| `values` | Names to show, such as `["ship_x", "score:word"]` |
| `play` | What to do before the breakpoints take effect, such as `[{"wait": 60}, {"key": "P", "frames": 18}]` |
| `stopOnEntry` | Whether to stop before the first instruction, after `play` |

The adapter cannot tell whether the snapshot, symbols and source come from the same build. Whatever starts it has to check that.

What you see is what the emulator does. It is not evidence of how a real Spectrum behaves.

## Work on it

    EMU198X_SPECTRUM=/path/to/emu198x-spectrum cargo test

The whole-session tests need that emulator, and bring their own small ROM. Without the variable they check nothing.

## Licence

MIT or Apache-2.0, as you prefer.
