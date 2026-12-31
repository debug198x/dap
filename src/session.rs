//! One debugging session: the editor's requests, and what the machine does.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::emulator::{Emulator, Registers, number};
use crate::program::{Program, Symbol};
use crate::protocol;
use crate::run::{Goal, Run, Stop};

/// The one thread and the one stack frame that the program has.
const THREAD: u64 = 1;
const FRAME: u64 = 1;
/// The numbers that `scopes` gives out, for `variables` to ask about.
const VALUES: u64 = 1;
const REGISTERS: u64 = 2;
const FLAGS: u64 = 3;

const MACHINES: [&str; 2] = ["spectrum_issue2_48k", "spectrum_issue3_48k"];
/// Frames to run without a stop before asking: a minute of play.
const LIMIT: u64 = 3000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Launch {
    emulator: PathBuf,
    machine: String,
    rom: Option<PathBuf>,
    /// The program in memory, as a `.sna`, `.z80` or `.szx` file.
    snapshot: PathBuf,
    /// The `.debug198x` file from the same build.
    symbols: PathBuf,
    /// Where the source files are. The assembler records only their names.
    source_root: PathBuf,
    /// Names to show, as `ship_x` for a byte or `score:word` for two.
    #[serde(default)]
    values: Vec<String>,
    /// What to do at the keyboard before the breakpoints take effect.
    #[serde(default)]
    play: Vec<Move>,
    #[serde(default)]
    stop_on_entry: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Move {
    Key { key: String, frames: u32 },
    Wait { wait: u32 },
}

struct Machine {
    emulator: Emulator,
    program: Program,
    launch: Launch,
    /// Addresses to stop at, for each source file.
    breakpoints: BTreeMap<String, Vec<u16>>,
    run: Option<Run>,
    /// Ticks to run before `Stop::Limit`.
    limit: u64,
}

pub struct Session<W> {
    output: W,
    count: u64,
    machine: Option<Machine>,
    /// The launch request, answered when the editor has set its breakpoints.
    launching: Option<Value>,
    finished: bool,
}

type Answer = Result<Value, String>;

impl<W: Write> Session<W> {
    pub fn new(output: W) -> Self {
        Self {
            output,
            count: 0,
            machine: None,
            launching: None,
            finished: false,
        }
    }

    /// Answer requests until the editor disconnects or goes away.
    pub fn serve(&mut self, requests: &Receiver<Value>) -> io::Result<()> {
        while !self.finished {
            let running = self.machine.as_ref().is_some_and(|m| m.run.is_some());
            if running {
                match requests.try_recv() {
                    Ok(request) => self.handle(&request)?,
                    Err(TryRecvError::Empty) => self.advance()?,
                    Err(TryRecvError::Disconnected) => break,
                }
            } else {
                match requests.recv() {
                    Ok(request) => self.handle(&request)?,
                    Err(_) => break,
                }
            }
        }
        Ok(())
    }

    fn send(&mut self, mut message: Value) -> io::Result<()> {
        self.count += 1;
        message["seq"] = self.count.into();
        protocol::write(&mut self.output, &message)
    }

    fn event(&mut self, name: &str, body: Value) -> io::Result<()> {
        self.send(json!({"type": "event", "event": name, "body": body}))
    }

    fn answer(&mut self, request: &Value, answer: Answer) -> io::Result<()> {
        let mut message = json!({
            "type": "response",
            "request_seq": request["seq"],
            "command": request["command"],
            "success": answer.is_ok(),
        });
        match answer {
            Ok(body) => message["body"] = body,
            Err(error) => {
                message["message"] = error.clone().into();
                // The format is a template, so the text goes in as a variable.
                message["body"] = json!({"error": {
                    "id": 1, "format": "{text}", "variables": {"text": error}, "showUser": true,
                }});
            }
        }
        self.send(message)
    }

    fn handle(&mut self, request: &Value) -> io::Result<()> {
        if request["type"] != "request" {
            return Ok(());
        }
        let arguments = &request["arguments"];
        match request["command"].as_str().unwrap_or_default() {
            "initialize" => self.answer(
                request,
                Ok(json!({
                    "supportsConfigurationDoneRequest": true,
                    "supportsEvaluateForHovers": true,
                    "supportsTerminateRequest": true,
                })),
            ),
            "launch" => match Machine::launch(arguments) {
                Ok(machine) => {
                    self.machine = Some(machine);
                    self.launching = Some(request.clone());
                    self.event("initialized", json!({}))
                }
                Err(error) => self.answer(request, Err(error)),
            },
            "configurationDone" => {
                self.answer(request, Ok(json!({})))?;
                self.begin()
            }
            "disconnect" | "terminate" => {
                self.machine = None;
                self.answer(request, Ok(json!({})))?;
                self.finished = request["command"] == "disconnect";
                if !self.finished {
                    self.event("terminated", json!({}))?;
                }
                Ok(())
            }
            "threads" => self.answer(
                request,
                Ok(json!({"threads": [{"id": THREAD, "name": "Z80"}]})),
            ),
            "pause" => {
                let running = self
                    .machine
                    .as_mut()
                    .is_some_and(|m| m.run.take().is_some());
                self.answer(request, Ok(json!({})))?;
                if running {
                    self.stopped("pause", None)?;
                }
                Ok(())
            }
            command => {
                let answer = match self.machine.as_mut() {
                    Some(machine) => machine.answer(command, arguments),
                    None => Err("No program is running".into()),
                };
                self.answer(request, answer)
            }
        }
    }

    /// Play the opening moves, then start running.
    fn begin(&mut self) -> io::Result<()> {
        let (Some(request), Some(machine)) = (self.launching.take(), self.machine.as_mut()) else {
            return Ok(());
        };
        let played = machine.play();
        let stop = machine.launch.stop_on_entry;
        let started = played.and_then(|()| {
            if stop {
                Ok(())
            } else {
                machine.start(Goal::Continue)
            }
        });
        let failed = started.is_err();
        self.answer(&request, started.map(|()| json!({})))?;
        if failed {
            self.machine = None;
        } else if stop {
            self.stopped("entry", None)?;
        }
        Ok(())
    }

    fn advance(&mut self) -> io::Result<()> {
        let Some(machine) = self.machine.as_mut() else {
            return Ok(());
        };
        match machine.advance() {
            Ok(None) => Ok(()),
            Ok(Some(Stop::Step)) => self.stopped("step", None),
            Ok(Some(Stop::Breakpoint)) => self.stopped("breakpoint", None),
            Ok(Some(Stop::Limit)) => self.stopped(
                "pause",
                Some("Paused: a minute of play has passed without a stop"),
            ),
            Err(error) => {
                self.machine = None;
                self.event(
                    "output",
                    json!({"category": "stderr", "output": format!("{error}\n")}),
                )?;
                self.event("terminated", json!({}))
            }
        }
    }

    fn stopped(&mut self, reason: &str, text: Option<&str>) -> io::Result<()> {
        let mut body = json!({"reason": reason, "threadId": THREAD, "allThreadsStopped": true});
        if let Some(text) = text {
            body["description"] = text.into();
            self.event(
                "output",
                json!({"category": "console", "output": format!("{text}.\n")}),
            )?;
        }
        self.event("stopped", body)
    }
}

impl Machine {
    fn launch(arguments: &Value) -> Result<Self, String> {
        let launch: Launch = serde_json::from_value(arguments.clone())
            .map_err(|error| format!("The launch settings are not right: {error}"))?;
        if !MACHINES.contains(&launch.machine.as_str()) {
            return Err(format!(
                "This version debugs only the 48K Spectrum ({}), not {}",
                MACHINES.join(" or "),
                launch.machine
            ));
        }
        let program = Program::read(&launch.symbols)?;
        for value in &launch.values {
            parse_value(&program, value)?;
        }
        let mut emulator =
            Emulator::start(&launch.emulator, &launch.machine, launch.rom.as_deref())?;
        let snapshot = std::path::absolute(&launch.snapshot).map_err(|error| error.to_string())?;
        emulator.call("load_snapshot", json!({"path": snapshot}))?;
        let frame = emulator.query("session.native_frame_ticks")?;
        let frame = frame.as_u64().ok_or("The emulator has no frame length")?;
        Ok(Self {
            emulator,
            program,
            launch,
            breakpoints: BTreeMap::new(),
            run: None,
            limit: LIMIT * frame,
        })
    }

    fn play(&mut self) -> Result<(), String> {
        for step in &self.launch.play {
            match step {
                Move::Key { key, frames } => self
                    .emulator
                    .call("press_key", json!({"key": key, "hold_frames": frames}))?,
                Move::Wait { wait } => self.emulator.call("run_frames", json!({"frames": wait}))?,
            };
        }
        Ok(())
    }

    fn start(&mut self, goal: Goal) -> Result<(), String> {
        self.run = Some(Run::new(
            goal,
            &mut self.emulator,
            &self.program,
            self.limit,
        )?);
        Ok(())
    }

    fn advance(&mut self) -> Result<Option<Stop>, String> {
        let Some(run) = self.run.as_mut() else {
            return Ok(None);
        };
        let breakpoints: Vec<u16> = self.breakpoints.values().flatten().copied().collect();
        let stop = run.slice(&mut self.emulator, &self.program, &breakpoints)?;
        if stop.is_some() {
            self.run = None;
        }
        Ok(stop)
    }

    fn answer(&mut self, command: &str, arguments: &Value) -> Answer {
        if command == "setBreakpoints" {
            return Ok(self.set_breakpoints(arguments));
        }
        if self.run.is_some() {
            return Err("The program is running. Pause it first".into());
        }
        let goal = match command {
            "continue" => Goal::Continue,
            "next" => Goal::Over,
            "stepIn" => Goal::Into,
            "stepOut" => Goal::Out,
            "stackTrace" => return self.stack(),
            "scopes" => return Ok(self.scopes()),
            "variables" => return self.variables(arguments),
            "evaluate" => return self.evaluate(arguments),
            _ => return Err(format!("{command} is not supported")),
        };
        self.start(goal)?;
        Ok(json!({"allThreadsContinued": true}))
    }

    /// The assembler's name for a file that the editor has open.
    fn file(&self, path: &Path) -> Option<&String> {
        self.program
            .files()
            .iter()
            .find(|name| same_file(&self.launch.source_root.join(name), path))
    }

    fn set_breakpoints(&mut self, arguments: &Value) -> Value {
        let path = PathBuf::from(arguments["source"]["path"].as_str().unwrap_or_default());
        let lines: Vec<u32> = arguments["breakpoints"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|breakpoint| u32::try_from(breakpoint["line"].as_u64()?).ok())
            .collect();
        let Some(file) = self.file(&path).cloned() else {
            let refused = json!({
                "verified": false, "message": "This file is not part of the program that is running",
            });
            return json!({"breakpoints": vec![refused; lines.len()]});
        };
        let mut stops = Vec::new();
        let answers: Vec<Value> = lines
            .iter()
            .map(|line| match self.program.stops(&file, *line) {
                Some((line, addresses)) => {
                    stops.extend(addresses);
                    json!({"verified": true, "line": line})
                }
                None => json!({
                    "verified": false, "message": "There is no code from here to the end of the file",
                }),
            })
            .collect();
        self.breakpoints.insert(file, stops);
        json!({"breakpoints": answers})
    }

    /// One frame. A Z80 keeps no record of which words on its stack are return
    /// addresses, so a longer list would be a guess.
    fn stack(&mut self) -> Answer {
        let at = self.emulator.registers()?;
        // A halted CPU is already past the HALT that it is waiting on.
        let pc = if at.halted {
            at.pc.wrapping_sub(1)
        } else {
            at.pc
        };
        let mut frame = json!({"id": FRAME, "line": 0, "column": 0});
        if let Some(place) = self.program.place(pc) {
            let path = self.launch.source_root.join(&place.file);
            frame["name"] = self.program.routine(pc).unwrap_or("program").into();
            frame["line"] = place.line.into();
            frame["column"] = 1.into();
            frame["source"] = json!({
                "name": path.file_name().map(|name| name.to_string_lossy()),
                "path": path,
            });
        } else {
            frame["name"] = format!("${pc:04X} (no source)").into();
        }
        Ok(json!({"stackFrames": [frame], "totalFrames": 1}))
    }

    fn scopes(&self) -> Value {
        let scope = |name: &str, reference: u64| json!({"name": name, "variablesReference": reference, "expensive": false});
        let mut scopes = vec![scope("Registers", REGISTERS), scope("Flags", FLAGS)];
        if !self.launch.values.is_empty() {
            scopes.insert(0, scope("Values", VALUES));
        }
        json!({"scopes": scopes})
    }

    fn variables(&mut self, arguments: &Value) -> Answer {
        let row = |name: &str, value: String| json!({"name": name, "value": value, "variablesReference": 0});
        let rows = match arguments["variablesReference"].as_u64() {
            Some(VALUES) => {
                let mut rows = Vec::new();
                for name in &self.launch.values {
                    let place = parse_value(&self.program, name)?;
                    let shown = name.split(':').next().unwrap_or(name);
                    rows.push(row(shown, read_value(&mut self.emulator, place)?));
                }
                rows
            }
            Some(REGISTERS) => {
                let registers = self.emulator.registers()?;
                [
                    "a", "f", "b", "c", "d", "e", "h", "l", "bc", "de", "hl", "ix", "iy", "sp",
                    "pc", "i", "r", "af_alt", "bc_alt", "de_alt", "hl_alt",
                ]
                .iter()
                .filter_map(|name| Some(row(name, register(&registers, name)?)))
                .collect()
            }
            Some(FLAGS) => {
                let registers = self.emulator.registers()?;
                [
                    ("s", "sign"),
                    ("z", "zero"),
                    ("h", "half carry"),
                    ("pv", "parity or overflow"),
                    ("n", "subtract"),
                    ("c", "carry"),
                ]
                .iter()
                .filter_map(|(flag, name)| {
                    let set = registers.all["flags"][flag].as_bool()?;
                    Some(row(name, if set { "set" } else { "clear" }.into()))
                })
                .collect()
            }
            _ => return Err("There is nothing there".into()),
        };
        Ok(json!({"variables": rows}))
    }

    /// A register, or a name from the source. Registers win, as they do in Z80.
    fn evaluate(&mut self, arguments: &Value) -> Answer {
        let text = arguments["expression"].as_str().unwrap_or_default().trim();
        let name = text.to_ascii_lowercase();
        let registers = self.emulator.registers()?;
        let value = match register(&registers, &name) {
            Some(value) => value,
            None => {
                let place = parse_value(&self.program, text)?;
                read_value(&mut self.emulator, place)?
            }
        };
        Ok(json!({"result": value, "variablesReference": 0}))
    }
}

enum Location {
    Byte(u16),
    Word(u16),
    Constant(u64),
}

fn parse_value(program: &Program, text: &str) -> Result<Location, String> {
    let (name, word) = match text.split_once(':') {
        Some((name, "word")) => (name, true),
        Some((name, "byte")) => (name, false),
        Some((_, size)) => return Err(format!("{size} is not a size. Use byte or word")),
        None => (text, false),
    };
    match program.symbol(name) {
        Some(Symbol::Address(address)) if word => Ok(Location::Word(address)),
        Some(Symbol::Address(address)) => Ok(Location::Byte(address)),
        Some(Symbol::Constant(value)) => Ok(Location::Constant(value)),
        None => Err(format!(
            "{name} is not a register or a name in this program"
        )),
    }
}

fn read_value(emulator: &mut Emulator, place: Location) -> Result<String, String> {
    Ok(match place {
        Location::Byte(address) => byte(emulator.read::<1>(address)?[0].into()),
        Location::Word(address) => word(emulator.read_word(address)?.into()),
        Location::Constant(value) => format!("{value} (${value:X})"),
    })
}

fn byte(value: u32) -> String {
    format!("{value} (${value:02X})")
}

fn word(value: u32) -> String {
    format!("{value} (${value:04X})")
}

fn register(registers: &Registers, name: &str) -> Option<String> {
    let value = number(registers.all.get(name)?)?;
    Some(if name.len() == 1 {
        byte(value)
    } else {
        word(value)
    })
}

/// Whether two paths are one file, though an editor may spell its path
/// differently, as through a link or with a small drive letter.
fn same_file(one: &Path, other: &Path) -> bool {
    match (one.canonicalize(), other.canonicalize()) {
        (Ok(one), Ok(other)) => one == other,
        _ => one == other,
    }
}
