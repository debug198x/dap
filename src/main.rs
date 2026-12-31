//! A debug adapter: it speaks the Debug Adapter Protocol to an editor on
//! standard input and output, and MCP to an Emu198x emulator that it starts.

mod emulator;
mod program;
mod protocol;
mod run;
mod session;

use std::io::{self, BufReader};
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("--version") => {
            println!("debug198x-dap {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some(_) => {
            eprintln!(
                "debug198x-dap takes no arguments except --version. An editor starts it, and \
                 talks to it on standard input and output."
            );
            return ExitCode::FAILURE;
        }
    }
    let (sender, requests) = mpsc::channel();
    // This thread ends with the process: nothing can interrupt a blocked read.
    thread::spawn(move || {
        let mut input = BufReader::new(io::stdin().lock());
        while let Ok(Some(message)) = protocol::read(&mut input) {
            if sender.send(message).is_err() {
                break;
            }
        }
    });
    match session::Session::new(io::stdout().lock()).serve(&requests) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("debug198x-dap: {error}");
            ExitCode::FAILURE
        }
    }
}
