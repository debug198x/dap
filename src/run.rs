//! Running and stepping, a short slice at a time, so that a pause is prompt.
//!
//! Interrupts need care. The CPU takes one between two instructions, and the
//! emulator counts that as a step of its own. Someone stepping through their
//! code did not ask to see it, so the whole interrupt runs as part of the step.

use crate::emulator::{Emulator, Ran, Registers, number};
use crate::program::{Place, Program};

/// About 10 ms of work for the emulator.
const SLICE: u64 = 20_000;
/// Instructions to step singly before looking for a pause.
const SINGLE: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    /// Run until a breakpoint.
    Continue,
    /// Go to another line, and through any call.
    Over,
    /// Go to another line, and into a call if it has source.
    Into,
    /// Run until this routine returns.
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Step,
    Breakpoint,
    /// It ran for the whole limit without stopping.
    Limit,
}

pub struct Run {
    goal: Goal,
    /// The line and stack pointer when the run began.
    from: Option<Place>,
    sp: u16,
    /// Run to here first, once the stack is back to this level.
    detour: Option<Detour>,
    /// Whether anything has run since the last stop.
    moved: bool,
    left: u64,
}

struct Detour {
    pc: u16,
    sp: u16,
    /// This goes back to an instruction that has not run yet.
    interrupted: bool,
}

/// What one step did.
enum Did {
    Instruction(Registers),
    Interrupt(Detour),
    /// The CPU is halted, and still waiting.
    Nothing,
}

impl Run {
    pub fn new(
        goal: Goal,
        emulator: &mut Emulator,
        program: &Program,
        limit: u64,
    ) -> Result<Self, String> {
        let at = emulator.registers()?;
        Ok(Self {
            goal,
            from: program.place(at.pc),
            sp: at.sp,
            detour: None,
            moved: false,
            left: limit,
        })
    }

    /// Run a little further. `None` means there is more to do.
    pub fn slice(
        &mut self,
        emulator: &mut Emulator,
        program: &Program,
        breakpoints: &[u16],
    ) -> Result<Option<Stop>, String> {
        if self.left == 0 {
            return Ok(Some(Stop::Limit));
        }
        if self.detour.is_some() || (self.goal == Goal::Continue && self.moved) {
            return self.fast(emulator, program, breakpoints);
        }
        for _ in 0..SINGLE {
            if let Some(stop) = self.single(emulator, program, breakpoints)? {
                return Ok(Some(stop));
            }
            if self.detour.is_some() || self.goal == Goal::Continue {
                break;
            }
        }
        Ok(None)
    }

    fn spend(&mut self, ticks: u64) {
        self.left = self.left.saturating_sub(ticks);
    }

    /// Run at full speed to a breakpoint, or to the end of the detour.
    fn fast(
        &mut self,
        emulator: &mut Emulator,
        program: &Program,
        breakpoints: &[u16],
    ) -> Result<Option<Stop>, String> {
        let mut targets = breakpoints.to_vec();
        targets.extend(self.detour.as_ref().map(|detour| detour.pc));
        let ran = emulator.run_to(&targets, SLICE)?;
        self.spend(ran.ticks);
        if !ran.reached {
            return Ok(None);
        }
        let at = emulator.registers()?;
        // A halted CPU waits with its program counter on the next instruction,
        // which has not been reached until the wait is over.
        if at.halted {
            let ran = wait_for_interrupt(emulator, &at)?;
            self.spend(ran.ticks);
            return Ok(None);
        }
        if let Some(detour) = self
            .detour
            .take_if(|detour| detour.pc == at.pc && detour.sp == at.sp)
        {
            // An instruction that was held up still has to run.
            return Ok(if detour.interrupted {
                None
            } else {
                self.arrived(&at, program, breakpoints)
            });
        }
        if breakpoints.contains(&at.pc) {
            return Ok(Some(Stop::Breakpoint));
        }
        // The detour's address, but deeper in the stack: a routine that calls itself.
        let ticks = emulator.step(1)?;
        self.spend(ticks);
        Ok(None)
    }

    /// Run one instruction, or start a detour around a call.
    fn single(
        &mut self,
        emulator: &mut Emulator,
        program: &Program,
        breakpoints: &[u16],
    ) -> Result<Option<Stop>, String> {
        let before = emulator.registers()?;
        let code = emulator.read::<2>(before.pc)?;
        let after = match self.step(emulator, &before)? {
            Did::Instruction(after) => after,
            Did::Interrupt(detour) => {
                self.detour = Some(detour);
                return Ok(None);
            }
            Did::Nothing => return Ok(None),
        };
        self.moved = true;
        let next = if after.halted {
            after.pc
        } else {
            before.pc.wrapping_add(length_if_skippable(code))
        };
        let called = is_call(code[0]) && after.sp == before.sp.wrapping_sub(2);
        let skip = match self.goal {
            Goal::Continue => false,
            Goal::Into => {
                (called && program.place(after.pc).is_none())
                    || repeats(code, &before, &after)
                    || after.halted
            }
            Goal::Over | Goal::Out => called || repeats(code, &before, &after) || after.halted,
        };
        if skip {
            // A call can have a breakpoint on its first instruction.
            if called && breakpoints.contains(&after.pc) {
                return Ok(Some(Stop::Breakpoint));
            }
            self.detour = Some(Detour {
                pc: next,
                sp: before.sp,
                interrupted: false,
            });
            return Ok(None);
        }
        let returned = returns(code) && after.sp == before.sp.wrapping_add(2);
        if self.goal == Goal::Out && returned && after.sp > self.sp {
            return Ok(Some(Stop::Step));
        }
        Ok(self.arrived(&after, program, breakpoints))
    }

    fn step(&mut self, emulator: &mut Emulator, before: &Registers) -> Result<Did, String> {
        if before.halted {
            let ran = wait_for_interrupt(emulator, before)?;
            self.spend(ran.ticks);
            if !ran.reached {
                return Ok(Did::Nothing);
            }
        } else {
            let ticks = emulator.step(1)?;
            self.spend(ticks);
        }
        let after = emulator.registers()?;
        // An interrupt pushes the address of the instruction that it held up. A
        // call pushes the address after itself, and PUSH goes on to the next.
        let pushed = after.sp == before.sp.wrapping_sub(2)
            && emulator.read_word(after.sp)? == before.pc
            && !(1..=2).contains(&after.pc.wrapping_sub(before.pc));
        Ok(if pushed {
            Did::Interrupt(Detour {
                pc: before.pc,
                sp: before.sp,
                interrupted: true,
            })
        } else {
            Did::Instruction(after)
        })
    }

    /// Whether the run stops now that an instruction has finished.
    fn arrived(&self, at: &Registers, program: &Program, breakpoints: &[u16]) -> Option<Stop> {
        if at.halted {
            return None;
        }
        if breakpoints.contains(&at.pc) {
            return Some(Stop::Breakpoint);
        }
        if !matches!(self.goal, Goal::Over | Goal::Into) {
            return None;
        }
        // A line can hold several instructions. One that jumps to its own start
        // has finished.
        let same_line = self.from.as_ref().is_some_and(|from| {
            at.pc != from.start
                && program
                    .place(at.pc)
                    .is_some_and(|place| (&place.file, place.line) == (&from.file, from.line))
        });
        (!same_line).then_some(Stop::Step)
    }
}

/// Run a halted CPU to the start of the interrupt routine, or for one slice.
fn wait_for_interrupt(emulator: &mut Emulator, at: &Registers) -> Result<Ran, String> {
    let vector = if at.all["im"] == 2 {
        // The table's low byte comes from an idle bus, which reads $FF.
        let page = number(&at.all["i"]).unwrap_or(0);
        emulator.read_word(u16::try_from(page << 8 | 0xFF).unwrap_or(0xFF))?
    } else {
        0x0038
    };
    emulator.run_to(&[vector], SLICE)
}

/// CALL and RST.
fn is_call(code: u8) -> bool {
    code == 0xCD || code & 0xC7 == 0xC4 || code & 0xC7 == 0xC7
}

/// RET, RETI and RETN.
fn returns(code: [u8; 2]) -> bool {
    code[0] == 0xC9 || code[0] & 0xC7 == 0xC0 || (code[0] == 0xED && code[1] & 0xC7 == 0x45)
}

/// LDIR and its relatives, when they have more to do.
fn repeats(code: [u8; 2], before: &Registers, after: &Registers) -> bool {
    code[0] == 0xED && code[1] & 0xF4 == 0xB0 && after.pc == before.pc
}

/// The length of an instruction that a step can run through.
fn length_if_skippable(code: [u8; 2]) -> u16 {
    match code[0] {
        0xED => 2,
        code if code == 0xCD || code & 0xC7 == 0xC4 => 3,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_are_recognised() {
        let calls = [0xCD, 0xC4, 0xCC, 0xD4, 0xDC, 0xE4, 0xEC, 0xF4, 0xFC];
        let restarts = [0xC7, 0xCF, 0xD7, 0xDF, 0xE7, 0xEF, 0xF7, 0xFF];
        for code in 0..=255 {
            let expected = calls.contains(&code) || restarts.contains(&code);
            assert_eq!(is_call(code), expected, "{code:02X}");
        }
        assert_eq!(length_if_skippable([0xDC, 0]), 3);
        assert_eq!(length_if_skippable([0xFF, 0]), 1);
        let conditional = [0xC0, 0xC8, 0xD0, 0xD8, 0xE0, 0xE8, 0xF0, 0xF8];
        for code in 0..=255 {
            let expected = code == 0xC9 || conditional.contains(&code);
            assert_eq!(returns([code, 0]), expected, "{code:02X}");
        }
        assert!(returns([0xED, 0x4D]) && returns([0xED, 0x45]));
        assert!(!returns([0xED, 0xB0]));
    }
}
