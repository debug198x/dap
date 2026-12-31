//! Whole sessions with a real emulator, on a small program and a small ROM of
//! our own. They need `EMU198X_SPECTRUM`, the path to `emu198x-spectrum`
//! v0.78.0 or later. Without it they pass and check nothing, except on CI.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

/// Each source line, and the bytes that it makes at $8000.
const PROGRAM: [(&str, &[u8]); 22] = [
    ("start:", &[]),
    (" ld hl,counter", &[0x21, 0x23, 0x80]),
    ("loop:", &[]),
    (" call bump", &[0xCD, 0x1B, 0x80]),      // $8003
    (" halt", &[0x76]),                       // $8006
    (" ld a,(counter)", &[0x3A, 0x23, 0x80]), // $8007
    (" cp 3", &[0xFE, 3]),                    // $800A
    (" jr nz,loop", &[0x20, 0xF5]),           // $800C
    (" ld de,$c000", &[0x11, 0x00, 0xC0]),    // $800E
    (" ld bc,2000", &[0x01, 0xD0, 0x07]),     // $8011
    (" ldir", &[0xED, 0xB0]),                 // $8014
    (" rst 8", &[0xCF]),                      // $8016
    ("ending:", &[]),
    (" nop", &[0x00]),             // $8017
    (" jr ending", &[0x18, 0xFD]), // $8018
    (" di", &[0xF3]),              // $801A, never reached
    ("bump:", &[]),
    (" push hl", &[0xE5]),                  // $801B
    (" inc (hl)", &[0x34]),                 // $801C
    (" call nothing", &[0xCD, 0x21, 0x80]), // $801D
    (" pop hl", &[0xE1]),                   // $8020
    ("nothing: ret", &[0xC9]),              // $8021: bump runs into it
];
const COUNTER: usize = 0x23;

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let folder =
            std::env::temp_dir().join(format!("debug198x dap {name} {}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let mut code = Vec::new();
        let mut rows = vec![
            json!({"t": "header", "format": "debug198x", "format_version": "0.1", "tool": "test",
                "tool_version": "0", "cpu": "z80", "dialect": "test", "sources": ["small.asm"]}),
            json!({"t": "section", "id": 0, "name": "code", "base": 0x8000}),
            json!({"t": "symbol", "kind": "label", "name": "counter", "section": 0, "offset": COUNTER}),
            json!({"t": "symbol", "kind": "const", "name": "limit", "value": 3}),
        ];
        for (index, (text, bytes)) in PROGRAM.iter().enumerate() {
            if let Some((name, _)) = text.split_once(':') {
                rows.push(json!({"t": "symbol", "kind": "label", "name": name, "section": 0, "offset": code.len()}));
            }
            if !bytes.is_empty() {
                rows.push(
                    json!({"t": "line", "file": "small.asm", "line": index + 1, "section": 0,
                    "offset": code.len(), "length": bytes.len()}),
                );
            }
            code.extend_from_slice(bytes);
        }
        let mut image = vec![0; 27 + 0xC000];
        image[19] = 4; // interrupts on
        image[23..25].copy_from_slice(&0x7F00_u16.to_le_bytes());
        image[25] = 1; // interrupt mode 1
        image[27 + 0x3F00..][..2].copy_from_slice(&0x8000_u16.to_le_bytes());
        image[27 + 0x4000..][..code.len()].copy_from_slice(&code);
        let mut rom = vec![0; 0x4000];
        rom[8] = 0xC9; // ret
        rom[0x38..0x3A].copy_from_slice(&[0xFB, 0xC9]); // ei, ret
        let text: Vec<&str> = PROGRAM.iter().map(|(text, _)| *text).collect();
        let rows: Vec<String> = rows.iter().map(Value::to_string).collect();
        fs::write(folder.join("small.sna"), image).unwrap();
        fs::write(folder.join("small.rom"), rom).unwrap();
        fs::write(folder.join("small.asm"), text.join("\n")).unwrap();
        fs::write(folder.join("small.debug198x"), rows.join("\n")).unwrap();
        Self(folder)
    }

    fn settings(&self, emulator: &Path) -> Value {
        json!({
            "emulator": emulator, "machine": "spectrum_issue3_48k", "rom": self.0.join("small.rom"),
            "snapshot": self.0.join("small.sna"), "symbols": self.0.join("small.debug198x"),
            "sourceRoot": self.0, "values": ["counter", "counter:word"],
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Editor {
    child: Child,
    input: ChildStdin,
    messages: Receiver<Value>,
    count: u64,
    events: Vec<Value>,
}

impl Editor {
    fn start() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_debug198x-dap"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (sender, messages) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let mut header = String::new();
                if output.read_line(&mut header).unwrap_or(0) == 0 {
                    break;
                }
                let length = header.trim().rsplit(' ').next().unwrap().parse().unwrap();
                let mut body = vec![0; length];
                output.read_line(&mut header).unwrap();
                output.read_exact(&mut body).unwrap();
                if sender.send(serde_json::from_slice(&body).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut editor = Self {
            child,
            input,
            messages,
            count: 0,
            events: Vec::new(),
        };
        editor.ask("initialize", json!({"adapterID": "debug198x"}));
        editor
    }

    fn send(&mut self, command: &str, arguments: Value) -> u64 {
        self.count += 1;
        let body = json!({"seq": self.count, "type": "request", "command": command, "arguments": arguments})
            .to_string();
        write!(self.input, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.count
    }

    fn next(&mut self) -> Value {
        self.messages
            .recv_timeout(Duration::from_secs(60))
            .expect("the adapter should answer")
    }

    fn response(&mut self, seq: u64) -> Value {
        loop {
            let message = self.next();
            if message["type"] == "event" {
                self.events.push(message);
            } else if message["request_seq"] == seq {
                return message;
            }
        }
    }

    fn ask(&mut self, command: &str, arguments: Value) -> Value {
        let seq = self.send(command, arguments);
        let response = self.response(seq);
        assert_eq!(response["success"], true, "{response}");
        response["body"].clone()
    }

    fn refusal(&mut self, command: &str, arguments: Value) -> String {
        let seq = self.send(command, arguments);
        let response = self.response(seq);
        assert_eq!(response["success"], false, "{response}");
        response["message"].as_str().unwrap().to_owned()
    }

    fn event(&mut self, name: &str) -> Value {
        loop {
            if let Some(index) = self.events.iter().position(|event| event["event"] == name) {
                return self.events.remove(index)["body"].clone();
            }
            let message = self.next();
            self.events.push(message);
        }
    }

    fn launch(&mut self, settings: Value, file: &Path, lines: &[u32]) -> Value {
        let launch = self.send("launch", settings);
        self.event("initialized");
        let breakpoints: Vec<Value> = lines.iter().map(|line| json!({"line": line})).collect();
        let set = self.ask(
            "setBreakpoints",
            json!({"source": {"path": file}, "breakpoints": breakpoints}),
        );
        self.ask("configurationDone", json!({}));
        let response = self.response(launch);
        assert_eq!(response["success"], true, "{response}");
        set["breakpoints"].clone()
    }

    fn stop(&mut self) -> (String, u64) {
        let reason = self.event("stopped")["reason"].as_str().unwrap().to_owned();
        (reason, self.line())
    }

    fn line(&mut self) -> u64 {
        self.ask("stackTrace", json!({"threadId": 1}))["stackFrames"][0]["line"]
            .as_u64()
            .unwrap()
    }

    fn go(&mut self, command: &str) -> (String, u64) {
        self.ask(command, json!({"threadId": 1}));
        self.stop()
    }

    fn step(&mut self, command: &str) -> u64 {
        let (reason, line) = self.go(command);
        assert_eq!(reason, "step", "at line {line}");
        line
    }

    fn value(&mut self, expression: &str) -> String {
        self.ask("evaluate", json!({"expression": expression}))["result"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn finish(mut self) {
        self.ask("disconnect", json!({}));
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn emulator() -> Option<PathBuf> {
    let path = std::env::var_os("EMU198X_SPECTRUM").map(PathBuf::from);
    assert!(
        path.is_some() || std::env::var_os("DEBUG198X_NEEDS_EMULATOR").is_none(),
        "set EMU198X_SPECTRUM"
    );
    path
}

/// Stop at the start of the small program.
fn small(name: &str, lines: &[u32]) -> Option<(Fixture, Editor)> {
    let emulator = emulator()?;
    let fixture = Fixture::new(name);
    let mut editor = Editor::start();
    let mut settings = fixture.settings(&emulator);
    settings["stopOnEntry"] = true.into();
    editor.launch(settings, &fixture.0.join("small.asm"), lines);
    assert_eq!(editor.stop(), ("entry".into(), 2));
    Some((fixture, editor))
}

#[test]
fn stepping_goes_over_calls_halts_and_interrupts() {
    let Some((_fixture, mut editor)) = small("over", &[]) else {
        return;
    };
    for pass in 1..=3 {
        assert_eq!(editor.step("next"), 4);
        assert_eq!(editor.step("next"), 5);
        assert_eq!(editor.value("counter"), format!("{pass} ($0{pass})"));
        // The halt lasts until an interrupt, which runs in the ROM.
        assert_eq!(editor.step("next"), 6);
        assert_eq!(editor.value("sp"), "32514 ($7F02)");
        assert_eq!(editor.step("next"), 7);
        assert_eq!(editor.step("next"), 8);
    }
    for line in [9, 10, 11] {
        assert_eq!(editor.step("next"), line);
    }
    // The block copy and the ROM call are one step each.
    assert_eq!(editor.step("next"), 12);
    assert_eq!(editor.value("bc"), "0 ($0000)");
    assert_eq!(editor.step("next"), 14);
    // Long enough to meet several interrupts. None of them shows.
    for _ in 0..200 {
        assert_eq!(editor.step("next"), 15);
        assert_eq!(editor.step("next"), 14);
    }
    editor.finish();
}

#[test]
fn stepping_goes_into_and_out_of_calls() {
    let Some((_fixture, mut editor)) = small("into", &[]) else {
        return;
    };
    assert_eq!(editor.step("stepIn"), 4);
    assert_eq!(editor.step("stepIn"), 18);
    // Out means out of bump, not out of the routine that it calls.
    assert_eq!(editor.step("stepOut"), 5);
    assert_eq!(editor.value("counter"), "1 ($01)");
    editor.finish();
}

#[test]
fn breakpoints_stop_every_time_and_can_move() {
    let Some((fixture, mut editor)) = small("break", &[6, 22]) else {
        return;
    };
    let file = fixture.0.join("small.asm");
    // Line 22 is a routine that is called, then run into.
    assert_eq!(editor.go("continue"), ("breakpoint".into(), 22));
    assert_eq!(editor.go("continue"), ("breakpoint".into(), 22));
    // Line 6 follows the halt. It stops once, after the interrupt.
    assert_eq!(editor.go("continue"), ("breakpoint".into(), 6));
    assert_eq!(editor.value("sp"), "32514 ($7F02)");
    // A breakpoint inside a call stops a step over it.
    assert_eq!(editor.step("next"), 7);
    assert_eq!(editor.step("next"), 8);
    assert_eq!(editor.step("next"), 4);
    assert_eq!(editor.go("next"), ("breakpoint".into(), 22));
    // Line 13 has only a label, so the breakpoint goes to the next line.
    let set = editor.ask(
        "setBreakpoints",
        json!({"source": {"path": file}, "breakpoints": [{"line": 13}, {"line": 99}]}),
    );
    assert_eq!(set["breakpoints"][0], json!({"verified": true, "line": 14}));
    assert_eq!(set["breakpoints"][1]["verified"], false);
    assert_eq!(editor.go("continue"), ("breakpoint".into(), 14));
    let other = editor.ask(
        "setBreakpoints",
        json!({"source": {"path": "/elsewhere/other.asm"}, "breakpoints": [{"line": 2}]}),
    );
    assert_eq!(other["breakpoints"][0]["verified"], false);
    editor.finish();
}

#[test]
fn values_and_registers_are_shown() {
    let Some((_fixture, mut editor)) = small("values", &[]) else {
        return;
    };
    assert_eq!(editor.step("next"), 4);
    let scopes = editor.ask("scopes", json!({"frameId": 1}));
    let mut shown = Vec::new();
    for scope in scopes["scopes"].as_array().unwrap() {
        let rows = editor.ask(
            "variables",
            json!({"variablesReference": scope["variablesReference"]}),
        );
        for row in rows["variables"].as_array().unwrap() {
            shown.push(format!(
                "{} {}",
                row["name"].as_str().unwrap(),
                row["value"].as_str().unwrap()
            ));
        }
    }
    for expected in [
        "counter 0 ($00)",
        "counter 0 ($0000)",
        "hl 32803 ($8023)",
        "a 0 ($00)",
        "pc 32771 ($8003)",
        "carry clear",
    ] {
        assert!(
            shown.iter().any(|row| row == expected),
            "{expected}: {shown:?}"
        );
    }
    assert_eq!(editor.value("HL"), "32803 ($8023)");
    assert_eq!(editor.value("limit"), "3 ($3)");
    let refusal = editor.refusal("evaluate", json!({"expression": "nowhere"}));
    assert!(refusal.contains("nowhere is not"), "{refusal}");
    editor.finish();
}

#[test]
fn a_program_can_be_paused() {
    let Some((_fixture, mut editor)) = small("pause", &[]) else {
        return;
    };
    editor.ask("continue", json!({}));
    let refusal = editor.refusal("stackTrace", json!({}));
    assert!(refusal.contains("Pause it first"), "{refusal}");
    assert_eq!(editor.go("pause").0, "pause");
    // It can land on any line that runs, or in the ROM, which has no source.
    let line = usize::try_from(editor.line()).unwrap();
    let runs = |line: usize| line != 16 && !PROGRAM[line - 1].1.is_empty();
    assert!(line == 0 || runs(line), "{line}");
    let (reason, _) = editor.go("next");
    assert_eq!(reason, "step");
    editor.finish();
}

#[test]
fn a_run_that_never_stops_is_limited() {
    let Some((_fixture, mut editor)) = small("limit", &[]) else {
        return;
    };
    assert_eq!(editor.go("continue").0, "pause");
    let text = editor.event("output")["output"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(text.contains("a minute of play"), "{text}");
    editor.finish();
}

#[test]
fn problems_at_launch_are_explained() {
    let fixture = Fixture::new("problems");
    let good = fixture.settings(Path::new("/nowhere/emulator"));
    let changed = |name: &str, value: Value| {
        let mut settings = good.clone();
        settings[name] = value;
        settings
    };
    for (settings, reason) in [
        (good.clone(), "Cannot start the emulator"),
        (changed("machine", json!("spectrum_128k")), "only the 48K"),
        (changed("values", json!(["nowhere"])), "nowhere is not"),
        (
            changed("symbols", json!("/nowhere")),
            "Cannot read the symbols",
        ),
        (json!({}), "launch settings"),
    ] {
        let mut editor = Editor::start();
        let refusal = editor.refusal("launch", settings);
        assert!(refusal.contains(reason), "{refusal}");
        editor.finish();
    }
    if let Some(emulator) = emulator() {
        let mut settings = fixture.settings(&emulator);
        settings["snapshot"] = json!("/nowhere.sna");
        let mut editor = Editor::start();
        let refusal = editor.refusal("launch", settings);
        assert!(refusal.contains("could not load_snapshot"), "{refusal}");
        editor.finish();
    }
}
