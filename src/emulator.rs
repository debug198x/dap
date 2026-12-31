//! An emulator with no window, driven over MCP.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// Every request asks for a bounded amount of work, far shorter than this.
const PATIENCE: Duration = Duration::from_secs(20);

pub struct Emulator {
    child: Child,
    input: ChildStdin,
    answers: Receiver<String>,
    errors: Receiver<String>,
    count: u64,
}

/// The registers that stepping needs, and the rest as the emulator gave them.
#[derive(Clone, Debug)]
pub struct Registers {
    pub pc: u16,
    pub sp: u16,
    pub halted: bool,
    pub all: Value,
}

pub struct Ran {
    pub reached: bool,
    pub ticks: u64,
}

impl Emulator {
    pub fn start(path: &Path, machine: &str, rom: Option<&Path>) -> Result<Self, String> {
        let mut command = Command::new(path);
        command.args(["--mcp", "--machine", machine]);
        if let Some(rom) = rom {
            command.arg("--rom").arg(rom);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("Cannot start the emulator {}: {error}", path.display()))?;
        let (Some(input), Some(output), Some(mut errors)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err("Cannot connect to the emulator".into());
        };
        let (sender, answers) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let (sender, error_text) = mpsc::channel();
        thread::spawn(move || {
            let mut text = Vec::new();
            let _ = errors.read_to_end(&mut text);
            let _ = sender.send(String::from_utf8_lossy(&text).into_owned());
        });
        let mut emulator = Self {
            child,
            input,
            answers,
            errors: error_text,
            count: 0,
        };
        emulator.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "debug198x-dap", "version": env!("CARGO_PKG_VERSION")},
            }),
        )?;
        Ok(emulator)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.count += 1;
        let message =
            json!({"jsonrpc": "2.0", "id": self.count, "method": method, "params": params});
        // If this fails, the emulator has stopped, and the read below says why.
        let _ = writeln!(self.input, "{message}").and_then(|()| self.input.flush());
        let line = match self.answers.recv_timeout(PATIENCE) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => return Err("The emulator is not answering".into()),
            Err(RecvTimeoutError::Disconnected) => {
                let text = self
                    .errors
                    .recv_timeout(Duration::from_secs(1))
                    .unwrap_or_default();
                let reason = text.trim().lines().last().unwrap_or("it gave no reason");
                return Err(format!("The emulator stopped: {reason}"));
            }
        };
        let answer: Value = serde_json::from_str(&line)
            .map_err(|error| format!("The emulator gave an answer that is not JSON: {error}"))?;
        if let Some(error) = answer.get("error") {
            return Err(format!(
                "The emulator refused: {}",
                error["message"].as_str().unwrap_or("no reason given")
            ));
        }
        Ok(answer["result"].clone())
    }

    pub fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        let result = self.request("tools/call", json!({"name": tool, "arguments": arguments}))?;
        let text = result["content"][0]["text"].as_str().unwrap_or("null");
        if result["isError"] == true {
            return Err(format!("The emulator could not {tool}: {text}"));
        }
        serde_json::from_str(text).map_err(|_| format!("The emulator could not {tool}: {text}"))
    }

    pub fn registers(&mut self) -> Result<Registers, String> {
        let all = self.call("query_cpu", json!({}))?["registers"].clone();
        let word = |name: &str| {
            number(&all[name])
                .and_then(|value| u16::try_from(value).ok())
                .ok_or_else(|| format!("The emulator did not give {name}"))
        };
        Ok(Registers {
            pc: word("pc")?,
            sp: word("sp")?,
            halted: all["halt"] == true,
            all,
        })
    }

    pub fn read<const N: usize>(&mut self, address: u16) -> Result<[u8; N], String> {
        let answer = self.call("memory_read", json!({"addr": address, "len": N}))?;
        serde_json::from_value::<Vec<u8>>(answer["bytes"].clone())
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| format!("The emulator could not read ${address:04X}"))
    }

    pub fn read_word(&mut self, address: u16) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.read(address)?))
    }

    /// Run whole instructions, and return the ticks they took.
    pub fn step(&mut self, instructions: u64) -> Result<u64, String> {
        let answer = self.call("step", json!({"instructions": instructions}))?;
        Ok(answer["ticks"].as_u64().unwrap_or(0))
    }

    /// Run until the program counter is at a target. It can be there already.
    pub fn run_to(&mut self, targets: &[u16], most: u64) -> Result<Ran, String> {
        // The emulator wants a target. With none, use an address the CPU cannot reach.
        let targets: Vec<u32> = if targets.is_empty() {
            vec![0x1_0000]
        } else {
            targets.iter().copied().map(u32::from).collect()
        };
        let answer = self.call(
            "run_until_any_pc",
            json!({"targets": targets, "max_steps": most}),
        )?;
        Ok(Ran {
            reached: answer["reached"] == true,
            ticks: answer["ticks"].as_u64().unwrap_or(0),
        })
    }

    pub fn query(&mut self, path: &str) -> Result<Value, String> {
        Ok(self.call("query", json!({"path": path}))?["result"]["value"].clone())
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A register: the emulator writes `$8C35`.
pub fn number(value: &Value) -> Option<u32> {
    u32::from_str_radix(value.as_str()?.strip_prefix('$')?, 16).ok()
}
