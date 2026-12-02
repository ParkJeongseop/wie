#![no_std]
extern crate alloc;

mod emulator;
mod graphics;
mod host;
mod module;
pub mod palette;
mod services;
mod text;
mod vm;

pub use self::{
    emulator::GvmEmulator,
    module::{Entry, Module},
    vm::{Fault, Services, Vm, VmResult},
};
