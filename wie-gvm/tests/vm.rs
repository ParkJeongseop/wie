use wie_gvm::{Entry, Module, Services, Vm, VmResult};

struct NoServices;

impl Services for NoServices {
    fn call(&mut self, opcode: u8, _: &mut Vm, _: &mut Module) -> VmResult<bool> {
        panic!("service {opcode:#x}")
    }
}

/// A script with `variables` (kind, count, initial words) and `code` at offset 0x40.
fn script(variables: &[(u8, u8, &[i16])], code: &[u8]) -> Vec<u8> {
    let mut data = vec![0u8; 0x40];
    data.extend_from_slice(code);
    let table = data.len();
    for (kind, count, initial) in variables {
        data.extend_from_slice(&[*kind, *count, !initial.is_empty() as u8, 0]);
    }
    let stream = data.len();
    for (_, count, initial) in variables {
        for index in 0..*count as usize {
            data.extend_from_slice(&initial.get(index).copied().unwrap_or(0).to_le_bytes());
        }
    }
    data[0x1c..0x1e].copy_from_slice(&0x40u16.to_le_bytes());
    data[0x2c..0x2e].copy_from_slice(&(table as u16).to_le_bytes());
    data[0x2e..0x30].copy_from_slice(&(stream as u16).to_le_bytes());
    let end = data.len() as u16;
    data[0x30..0x32].copy_from_slice(&end.to_le_bytes());
    data[0x32..0x34].copy_from_slice(&end.to_le_bytes());
    data
}

fn run(module: &mut Module) {
    let entry = module.entry(Entry::Start);
    Vm::run(module, &mut NoServices, entry).unwrap();
}

fn word(module: &Module, variable: usize, index: usize) -> i16 {
    let location = module.variables[variable].location.add(index * 2);
    module.read_word(location)
}

#[test]
fn arithmetic_wraps_and_divides_toward_zero() {
    // var0[0] = (-7 / 2) ; var0[1] = 32767 + 1 ; var0[2] = -7 % 2
    let code = [
        0x05, 0xf9, 0x05, 0x02, 0x15, 0x0a, 0x00, // push -7, push 2, div, store var0[0]
        0x06, 0x7f, 0xff, 0x05, 0x01, 0x12, 0x09, 0x00, 0x01, // push 32767, push 1, add, store var0[1]
        0x05, 0xf9, 0x05, 0x02, 0x16, 0x09, 0x00, 0x02, // remainder into var0[2]
        0xff,
    ];
    let mut module = Module::load(&script(&[(1, 3, &[])], &code)).unwrap();
    run(&mut module);
    assert_eq!([word(&module, 0, 0), word(&module, 0, 1), word(&module, 0, 2)], [-3, -32768, -1]);
}

#[test]
fn indexed_moves_branches_and_calls() {
    // var1 = [2] (index), var0 = [10, 20, 30]
    // var0[var1[0]] += 5 via 0x38; call a subroutine that copies var0[2] into var0[0]; loop until var0[1] reaches 23
    let code = [
        0x38, 0x00, 0x01, 0x05, // 0x40: var0[var1[0]] += 5
        0x44, 0x00, 0x53, // 0x44: call 0x53
        0x39, 0x00, 0x01, 0x01, // 0x47: var0[1] += 1
        0x03, 0x00, 0x01, 0x3c, 0x17, 0x00, 0x47, // 0x4b: push var0[1]; if < 23 goto 0x47
        0xff, // 0x52
        0x2f, 0x00, 0x00, 0x00, 0x02, // 0x53: var0[0] = var0[2]
        0x45, // ret
    ];
    let mut module = Module::load(&script(&[(1, 3, &[10, 20, 30]), (0, 1, &[2])], &code)).unwrap();
    run(&mut module);
    assert_eq!([word(&module, 0, 0), word(&module, 0, 1), word(&module, 0, 2)], [35, 23, 35]);
}

#[test]
fn references_resolve_to_image_and_heap_words() {
    // push ref(var0[1]) (heap) and ref(var1[0]) (image), dereference both into var0[0] and var0[2]
    let code = [0x4c, 0x00, 0x01, 0x4e, 0x0a, 0x00, 0x4d, 0x01, 0x4e, 0x09, 0x00, 0x02, 0xff];
    let mut module = Module::load(&script(&[(1, 3, &[0, 7, 0]), (0, 1, &[9])], &code)).unwrap();
    run(&mut module);
    assert_eq!([word(&module, 0, 0), word(&module, 0, 2)], [7, 9]);
    // The image's variable words start with the initial words of the heap variable before it.
    assert_eq!(module.reference(module.variables[1].location), 0x4000 | 3);
}

#[test]
fn out_of_range_index_faults() {
    let code = [0x03, 0x00, 0x05, 0xff];
    let mut module = Module::load(&script(&[(1, 3, &[])], &code)).unwrap();
    let entry = module.entry(Entry::Start);
    let fault = Vm::run(&mut module, &mut NoServices, entry).unwrap_err();
    assert_eq!((fault.code, fault.pc, fault.opcode), (12, 0x40, 0x03));
}
