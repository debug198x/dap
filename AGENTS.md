# debug198x-dap

The 198x family's debug adapter. [`README.md`](README.md) says what it does and does not do.

## Rules

- **It is one more MCP client of the emulator.** It depends on no Emu198x crate, and the emulator does not speak DAP.
- **It reads the `.debug198x` format and does not change it.** That format is frozen in [`debug198x`](https://github.com/debug198x/debug198x). A missing fact is a request to that project, not a private field.
- **It belongs to no editor.** Settings that only one program or editor needs go in the client.
- **Never guess.** Say when an address has no source, a breakpoint has no code or a program cannot be debugged yet.

## Layout

- `src/protocol.rs`: DAP's message framing
- `src/emulator.rs`: the emulator process and its MCP calls
- `src/program.rs`: source lines and names, from the `.debug198x` file
- `src/run.rs`: running and stepping, a short slice at a time
- `src/session.rs`: DAP requests, answers and events
- `tests/session.rs`: whole sessions with a real emulator

## Things that are easy to get wrong

- The emulator applies key presses only when it runs whole frames, so `play` finishes before breakpoints take effect.
- The emulator takes an interrupt as a step of its own.
- A halted CPU has its program counter on the instruction after the `HALT`, which it has not reached.

Before pushing, run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and the tests with `EMU198X_SPECTRUM` set. Commit titles are conventional commits.
