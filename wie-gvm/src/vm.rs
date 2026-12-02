use crate::module::{Location, Module};

const STACK_SLOTS: usize = 65;
const RETURN_SLOTS: usize = 16;
/// Instructions one event may run before it is treated as hung.
const STEP_LIMIT: u64 = 50_000_000;

/// Why a script stopped: the original player's error code and where it happened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Fault {
    pub code: u8,
    pub pc: u32,
    pub opcode: u8,
}

pub const ABORT: u8 = 0;
pub const DIVIDE_BY_ZERO: u8 = 1;
pub const REMAINDER_BY_ZERO: u8 = 2;
pub const STACK_OVERFLOW: u8 = 5;
pub const CALL_DEPTH: u8 = 6;
pub const BAD_OPCODE: u8 = 7;
pub const BAD_VARIABLE: u8 = 8;
pub const BAD_RESOURCE: u8 = 9;
pub const BAD_ADDRESS: u8 = 10;
pub const BAD_INDEX: u8 = 12;
/// Not the original's: an operation this implementation does not have.
pub const UNSUPPORTED: u8 = 0xf0;
/// Not the original's: an event that did not finish.
pub const HUNG: u8 = 0xf1;

pub type VmResult<T> = core::result::Result<T, u8>;

/// The library services, opcodes 0x51 and up.
pub trait Services {
    /// Runs service `opcode`. `Ok(false)` ends the event (the script handed control back).
    fn call(&mut self, opcode: u8, vm: &mut Vm, module: &mut Module) -> VmResult<bool>;
}

/// The interpreter state of one event: the operand and return stacks and the program counter.
pub struct Vm {
    stack: [i16; STACK_SLOTS],
    sp: i32,
    saved_sp: i32,
    returns: [u32; RETURN_SLOTS],
    rsp: i32,
    pub pc: u32,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    pub fn new() -> Self {
        Self {
            stack: [0; STACK_SLOTS],
            sp: -1,
            saved_sp: -1,
            returns: [0; RETURN_SLOTS],
            rsp: -1,
            pc: 0,
        }
    }

    pub fn push(&mut self, value: i16) -> VmResult<()> {
        if self.sp + 1 >= STACK_SLOTS as i32 {
            return Err(STACK_OVERFLOW);
        }
        self.sp += 1;
        self.stack[self.sp as usize] = value;
        Ok(())
    }

    pub fn pop(&mut self) -> i16 {
        let value = self.top();
        self.sp -= 1;
        value
    }

    pub fn top(&self) -> i16 {
        self.slot(0)
    }

    fn set_top(&mut self, value: i16) {
        self.set_slot(0, value)
    }

    /// The slot `depth` below the top. The original never checks for underflow; reading below the
    /// stack gives 0 here.
    pub fn slot(&self, depth: i32) -> i16 {
        let index = self.sp - depth;
        if (0..STACK_SLOTS as i32).contains(&index) {
            self.stack[index as usize]
        } else {
            0
        }
    }

    pub fn set_slot(&mut self, depth: i32, value: i16) {
        let index = self.sp - depth;
        if (0..STACK_SLOTS as i32).contains(&index) {
            self.stack[index as usize] = value;
        }
    }

    /// The index of the top slot; -1 when the stack is empty.
    pub fn depth(&self) -> i32 {
        self.sp
    }

    /// Drops `count` values.
    pub fn drop(&mut self, count: i32) {
        self.sp -= count;
    }

    fn fetch(&mut self, module: &Module) -> u8 {
        let value = module.image.get(self.pc as usize).copied().unwrap_or(0xff);
        self.pc += 1;
        value
    }

    fn fetch_u16(&mut self, module: &Module) -> u16 {
        let high = self.fetch(module) as u16;
        let low = self.fetch(module) as u16;
        high << 8 | low
    }

    /// Element `index` of variable `variable`, checked against its length unless `unchecked`.
    fn element(module: &Module, variable: u8, index: i16, checked: bool) -> VmResult<Location> {
        let variable = module.variables.get(variable as usize).ok_or(BAD_VARIABLE)?;
        if checked && (index < 0 || index as i32 >= variable.count as i32) {
            return Err(BAD_INDEX);
        }
        let location = variable.location.add(index as usize * 2);
        if !module.holds_word(location) {
            return Err(BAD_ADDRESS);
        }
        Ok(location)
    }

    /// `var[a][var[b][c]]`
    fn mode_a(&mut self, module: &Module) -> VmResult<Location> {
        let (a, b, c) = (self.fetch(module), self.fetch(module), self.fetch(module));
        let index = module.read_word(Self::element(module, b, c as i16, true)?);
        Self::element(module, a, index, true)
    }

    /// `var[a][var[b][0]]`
    fn mode_b(&mut self, module: &Module) -> VmResult<Location> {
        let (a, b) = (self.fetch(module), self.fetch(module));
        let index = module.read_word(Self::element(module, b, 0, false)?);
        Self::element(module, a, index, true)
    }

    /// `var[a][i]`
    fn mode_c(&mut self, module: &Module) -> VmResult<Location> {
        let (a, i) = (self.fetch(module), self.fetch(module));
        Self::element(module, a, i as i16, true)
    }

    /// `var[a][0]`
    fn mode_d(&mut self, module: &Module) -> VmResult<Location> {
        let a = self.fetch(module);
        Self::element(module, a, 0, false)
    }

    fn mode(&mut self, module: &Module, mode: u8) -> VmResult<Location> {
        match mode {
            0 => self.mode_a(module),
            1 => self.mode_b(module),
            2 => self.mode_c(module),
            _ => self.mode_d(module),
        }
    }

    fn binary(&mut self, operation: impl Fn(i16, i16) -> i16) {
        let right = self.pop();
        let left = self.top();
        self.set_top(operation(left, right));
    }

    fn branch(&mut self, module: &Module, condition: bool) {
        let target = self.fetch_u16(module);
        if condition {
            self.pc = target as u32;
        }
    }

    /// Runs the event whose code starts at `entry` until it ends or faults.
    pub fn run(module: &mut Module, services: &mut dyn Services, entry: u16) -> Result<(), Fault> {
        if entry == 0 {
            return Ok(());
        }
        let mut vm = Vm::new();
        vm.pc = entry as u32;
        let mut steps = 0u64;
        loop {
            let pc = vm.pc;
            let opcode = vm.fetch(module);
            let fault = |code| Fault { code, pc, opcode };
            steps += 1;
            if steps > STEP_LIMIT {
                return Err(fault(HUNG));
            }
            match vm.step(opcode, module, services) {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(code) => return Err(fault(code)),
            }
        }
    }

    /// Runs one instruction; `Ok(false)` ends the event.
    fn step(&mut self, opcode: u8, module: &mut Module, services: &mut dyn Services) -> VmResult<bool> {
        match opcode {
            0x00 | 0x47 => {}
            0x01..=0x04 => {
                let location = self.mode(module, opcode - 0x01)?;
                self.push(module.read_word(location))?;
            }
            0x05 => {
                let value = self.fetch(module) as i8 as i16;
                self.push(value)?;
            }
            0x06 => {
                let value = self.fetch_u16(module) as i16;
                self.push(value)?;
            }
            0x07..=0x0a => {
                if self.sp >= 0x40 {
                    return Err(STACK_OVERFLOW);
                }
                let location = self.mode(module, opcode - 0x07)?;
                let value = self.pop();
                module.write_word(location, value);
            }
            0x0b => self.saved_sp = self.sp,
            0x0c => self.sp = self.saved_sp,
            0x0d => self.set_top(self.top().wrapping_add(1)),
            0x0e => self.set_top(self.top().wrapping_sub(1)),
            0x0f => self.push(self.top())?,
            0x10 => self.set_top(self.top().wrapping_neg()),
            0x11 => {
                let (top, next) = (self.slot(0), self.slot(1));
                self.set_slot(0, next);
                self.set_slot(1, top);
            }
            0x12 => self.binary(i16::wrapping_add),
            0x13 => self.binary(i16::wrapping_sub),
            0x14 => self.binary(i16::wrapping_mul),
            0x15 | 0x16 => {
                let right = self.pop();
                if right == 0 {
                    return Err(if opcode == 0x15 { DIVIDE_BY_ZERO } else { REMAINDER_BY_ZERO });
                }
                let left = self.top() as i32;
                let value = if opcode == 0x15 { left / right as i32 } else { left % right as i32 };
                self.set_top(value as i16);
            }
            0x17 => self.binary(|l, r| l & r),
            0x18 => self.binary(|l, r| l | r),
            0x19 => self.set_top((self.top() == 0) as i16),
            0x1a => self.binary(|l, r| l ^ r),
            0x1b => self.binary(|l, r| ((l as i32) >> (r as u8 & 0x1f)) as i16),
            0x1c => self.binary(|l, r| ((l as i32) << (r as u8 & 0x1f)) as i16),
            0x1d => self.binary(|l, r| (l > r) as i16),
            0x1e => self.binary(|l, r| (l < r) as i16),
            0x1f => self.binary(|l, r| (l >= r) as i16),
            0x20 => self.binary(|l, r| (l <= r) as i16),
            0x21 => self.binary(|l, r| (l == r) as i16),
            0x22 => self.binary(|l, r| (l != r) as i16),
            0x23..=0x36 => {
                if opcode == 0x27 && self.sp >= 0x40 {
                    return Err(STACK_OVERFLOW);
                }
                let index = opcode - 0x23;
                let destination = self.mode(module, index / 5)?;
                let value = if index % 5 == 4 {
                    self.fetch(module) as i8 as i16
                } else {
                    module.read_word(self.mode(module, index % 5)?)
                };
                module.write_word(destination, value);
            }
            0x37..=0x3a => {
                let location = self.mode(module, opcode - 0x37)?;
                let increment = self.fetch(module) as i8 as i16;
                module.write_word(location, module.read_word(location).wrapping_add(increment));
            }
            0x3b..=0x40 => {
                let value = self.pop();
                let constant = self.fetch(module) as i8 as i16;
                let condition = match opcode {
                    0x3b => value > constant,
                    0x3c => value < constant,
                    0x3d => value >= constant,
                    0x3e => value <= constant,
                    0x3f => value == constant,
                    _ => value != constant,
                };
                self.branch(module, condition);
            }
            0x41 => self.branch(module, true),
            0x42 => {
                let value = self.pop();
                self.branch(module, value != 0);
            }
            0x43 => {
                let value = self.pop();
                self.branch(module, value == 0);
            }
            0x44 => {
                if self.rsp + 1 >= RETURN_SLOTS as i32 {
                    return Err(CALL_DEPTH);
                }
                let target = self.fetch_u16(module);
                self.rsp += 1;
                self.returns[self.rsp as usize] = self.pc;
                self.pc = target as u32;
            }
            0x45 => {
                if self.rsp < 0 {
                    return Ok(false);
                }
                self.pc = self.returns[self.rsp as usize];
                self.rsp -= 1;
            }
            0x46 => return Err(ABORT),
            0x48..=0x4b => {
                let location = self.mode(module, opcode - 0x48)?;
                module.write_word(location, self.top());
            }
            0x4c | 0x4d => {
                let location = if opcode == 0x4c { self.mode_c(module)? } else { self.mode_d(module)? };
                self.push(module.reference(location))?;
            }
            0x4e => {
                let location = module.dereference(self.top()).ok_or(BAD_INDEX)?;
                self.set_top(module.read_word(location));
            }
            0x4f | 0x50 => {
                let (value, index) = (self.slot(0), self.slot(1));
                let location = module.heap_word(index).ok_or(BAD_ADDRESS)?;
                module.write_word(location, value);
                if opcode == 0x4f {
                    self.drop(2);
                } else {
                    self.drop(1);
                    self.set_top(value);
                }
            }
            0x51..=0xf2 => return services.call(opcode, self, module),
            0xff => return Ok(false),
            _ => return Err(BAD_OPCODE),
        }
        Ok(true)
    }
}
