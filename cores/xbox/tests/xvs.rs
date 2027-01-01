use xbox::xvs::{self, Error, output};

const XYZW: [u32; 4] = [0, 1, 2, 3];

/// An operand: where it comes from (1 temporary, 2 input, 3 constant), the temporary's number,
/// negation and swizzle.
#[derive(Clone, Copy)]
struct Operand {
    mux: u32,
    register: u32,
    negate: bool,
    swizzle: [u32; 4],
}

const NONE: Operand = Operand { mux: 0, register: 0, negate: false, swizzle: XYZW };

fn temp(register: u32) -> Operand {
    Operand { mux: 1, register, negate: false, swizzle: XYZW }
}
fn input() -> Operand {
    Operand { mux: 2, register: 0, negate: false, swizzle: XYZW }
}
fn constant() -> Operand {
    Operand { mux: 3, register: 0, negate: false, swizzle: XYZW }
}
fn swizzled(operand: Operand, swizzle: [u32; 4]) -> Operand {
    Operand { swizzle, ..operand }
}
fn negated(operand: Operand) -> Operand {
    Operand { negate: true, ..operand }
}

#[derive(Clone, Copy)]
struct Slot {
    mac: u32,
    ilu: u32,
    a: Operand,
    b: Operand,
    c: Operand,
    v: u32,
    constant: u32,
    relative: bool,
    out_r: u32,
    mac_mask: u32,
    ilu_mask: u32,
    o_mask: u32,
    /// 0 writes a constant, 1 an output register.
    orb: u32,
    out_address: u32,
    /// 0 sends the MAC result to the output, 1 the ILU result.
    out_mux: u32,
    last: bool,
}

const BLANK: Slot = Slot {
    mac: 0,
    ilu: 0,
    a: NONE,
    b: NONE,
    c: NONE,
    v: 0,
    constant: 0,
    relative: false,
    out_r: 0,
    mac_mask: 0,
    ilu_mask: 0,
    o_mask: 0,
    orb: 1,
    out_address: 0,
    out_mux: 0,
    last: false,
};

fn encode(slot: Slot) -> [u32; 4] {
    let swizzle = |s: [u32; 4], first: u32| (0..4).fold(0, |bits, i| bits | s[i] << (first - 2 * i as u32));
    let c_register = slot.c.register;
    [
        0,
        slot.ilu << 25
            | slot.mac << 21
            | slot.constant << 13
            | slot.v << 9
            | u32::from(slot.a.negate) << 8
            | swizzle(slot.a.swizzle, 6),
        slot.a.register << 28
            | slot.a.mux << 26
            | u32::from(slot.b.negate) << 25
            | swizzle(slot.b.swizzle, 23)
            | slot.b.register << 13
            | slot.b.mux << 11
            | u32::from(slot.c.negate) << 10
            | swizzle(slot.c.swizzle, 8)
            | c_register >> 2,
        (c_register & 3) << 30
            | slot.c.mux << 28
            | slot.mac_mask << 24
            | slot.out_r << 20
            | slot.ilu_mask << 16
            | slot.o_mask << 12
            | slot.orb << 11
            | slot.out_address << 3
            | slot.out_mux << 2
            | u32::from(slot.relative) << 1
            | u32::from(slot.last),
    ]
}

const MOV: u32 = 1;
const MUL: u32 = 2;
const ADD: u32 = 3;
const MAD: u32 = 4;
const DP3: u32 = 5;
const DPH: u32 = 6;
const DP4: u32 = 7;
const DST: u32 = 8;
const MIN: u32 = 9;
const MAX: u32 = 10;
const SLT: u32 = 11;
const SGE: u32 = 12;
const ARL: u32 = 13;
const RCP: u32 = 2;
const RCC: u32 = 3;
const RSQ: u32 = 4;
const EXP: u32 = 5;
const LOG: u32 = 6;
const LIT: u32 = 7;

fn no_attributes() -> [[f32; 4]; 16] {
    [[0.0; 4]; 16]
}

/// `MOV oPos, v0` ending the program.
fn pass_through() -> Slot {
    Slot { mac: MOV, a: input(), o_mask: 15, last: true, ..BLANK }
}

fn run(program: &[Slot], constants: &[[f32; 4]], inputs: &[[f32; 4]; 16]) -> Result<[[f32; 4]; 16], Error> {
    let words: Vec<[u32; 4]> = program.iter().copied().map(encode).collect();
    xvs::run(&words, 0, constants, inputs)
}

#[test]
fn a_mov_to_the_position_output_ends_the_program() {
    let mut attributes = no_attributes();
    attributes[0] = [1.0, 2.0, 3.0, 4.0];
    let out = run(&[pass_through()], &[], &attributes).unwrap();
    assert_eq!(out[output::POSITION], [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(out[output::DIFFUSE], [0.0; 4]);
}

#[test]
fn a_program_without_a_final_slot_runs_off_the_end() {
    let slot = Slot { last: false, ..pass_through() };
    assert_eq!(run(&[slot], &[], &no_attributes()), Err(Error::NoFinalSlot));
    assert_eq!(xvs::run(&[], 0, &[], &no_attributes()), Err(Error::NoFinalSlot));
}

#[test]
fn a_program_starts_at_the_slot_it_is_told_to() {
    let skipped = Slot { mac: MOV, a: input(), v: 1, o_mask: 15, out_address: 3, ..BLANK };
    let words = [encode(skipped), encode(pass_through())];
    let mut attributes = no_attributes();
    attributes[0] = [5.0; 4];
    attributes[1] = [9.0; 4];
    let out = xvs::run(&words, 1, &[], &attributes).unwrap();
    assert_eq!(out[output::POSITION], [5.0; 4]);
    assert_eq!(out[output::DIFFUSE], [0.0; 4]);
}

#[test]
fn a_matrix_transform_is_four_dot_products_into_a_temporary() {
    // The position times the matrix whose rows are c0..c3 (each DP4 writes one component).
    let rows: [[f32; 4]; 4] = [
        [2.0, 0.0, 0.0, 0.0],
        [0.0, 3.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [10.0, 20.0, 30.0, 1.0],
    ];
    let mut program = Vec::new();
    for (row, mask) in [8, 4, 2, 1].into_iter().enumerate() {
        program.push(Slot {
            mac: DP4,
            a: input(),
            b: constant(),
            constant: row as u32,
            out_r: 0,
            mac_mask: mask,
            ..BLANK
        });
    }
    program.push(Slot { mac: MOV, a: temp(0), o_mask: 15, last: true, ..BLANK });
    let mut attributes = no_attributes();
    attributes[0] = [1.0, 1.0, 1.0, 1.0];
    let out = run(&program, &rows, &attributes).unwrap();
    assert_eq!(out[output::POSITION], [2.0, 3.0, 1.0, 61.0]);
}

#[test]
fn swizzle_and_negate_apply_to_an_operand_before_the_operation() {
    let mut attributes = no_attributes();
    attributes[0] = [1.0, 2.0, 3.0, 4.0];
    let slot = Slot {
        a: negated(swizzled(input(), [3, 2, 1, 0])),
        ..pass_through()
    };
    let out = run(&[slot], &[], &attributes).unwrap();
    assert_eq!(out[output::POSITION], [-4.0, -3.0, -2.0, -1.0]);
}

#[test]
fn the_write_mask_picks_components_and_the_rest_keep_their_values() {
    let mut attributes = no_attributes();
    attributes[0] = [1.0, 2.0, 3.0, 4.0];
    attributes[1] = [5.0, 6.0, 7.0, 8.0];
    let program = [
        Slot { mac: MOV, a: input(), out_address: 3, o_mask: 15, ..BLANK },
        // mask 0b0101: y and w
        Slot { mac: MOV, a: input(), v: 1, out_address: 3, o_mask: 5, ..BLANK },
        pass_through(),
    ];
    let out = run(&program, &[], &attributes).unwrap();
    assert_eq!(out[output::DIFFUSE], [1.0, 6.0, 3.0, 8.0]);
}

#[test]
fn the_operations_of_the_mac() {
    let mut attributes = no_attributes();
    attributes[0] = [1.0, 2.0, 3.0, 4.0];
    attributes[1] = [5.0, 6.0, 7.0, 8.0];
    let consts = [[0.5, 0.5, 0.5, 0.5]];
    let cases: [(u32, [f32; 4]); 9] = [
        (MUL, [5.0, 12.0, 21.0, 32.0]),
        (DP3, [38.0; 4]),
        (DPH, [46.0; 4]),
        (DP4, [70.0; 4]),
        (DST, [1.0, 12.0, 3.0, 8.0]),
        (MIN, [1.0, 2.0, 3.0, 4.0]),
        (MAX, [5.0, 6.0, 7.0, 8.0]),
        (SLT, [1.0; 4]),
        (SGE, [0.0; 4]),
    ];
    for (op, expected) in cases {
        let slot = Slot {
            mac: op,
            a: input(),
            b: swizzled(input(), XYZW),
            v: 0,
            o_mask: 15,
            last: true,
            ..BLANK
        };
        // b reads the same v register as a; load v1 for b by pairing with a temp copy.
        let program = [
            Slot { mac: MOV, a: input(), v: 1, out_r: 2, mac_mask: 15, ..BLANK },
            Slot { b: temp(2), ..slot },
        ];
        let out = run(&program, &consts, &attributes).unwrap();
        assert_eq!(out[output::POSITION], expected, "mac op {op}");
    }
    // ADD takes A and C; MAD multiplies A by B and adds C.
    let add = Slot { mac: ADD, a: input(), c: constant(), o_mask: 15, last: true, ..BLANK };
    assert_eq!(run(&[add], &consts, &attributes).unwrap()[0], [1.5, 2.5, 3.5, 4.5]);
    let mad = [
        Slot { mac: MOV, a: input(), v: 1, out_r: 2, mac_mask: 15, ..BLANK },
        Slot { mac: MAD, a: input(), b: temp(2), c: constant(), o_mask: 15, last: true, ..BLANK },
    ];
    assert_eq!(run(&mad, &consts, &attributes).unwrap()[0], [5.5, 12.5, 21.5, 32.5]);
}

#[test]
fn a_zero_factor_makes_zero_even_against_infinity() {
    let mut attributes = no_attributes();
    attributes[0] = [0.0, f32::INFINITY, 2.0, 0.0];
    attributes[1] = [f32::INFINITY, 0.0, 3.0, f32::NAN];
    let program = [
        Slot { mac: MOV, a: input(), v: 1, out_r: 2, mac_mask: 15, ..BLANK },
        Slot { mac: MUL, a: input(), b: temp(2), o_mask: 15, last: true, ..BLANK },
    ];
    assert_eq!(run(&program, &[], &attributes).unwrap()[0], [0.0, 0.0, 6.0, 0.0]);
}

#[test]
fn the_ilu_reads_one_component_of_c_and_writes_all_it_is_masked_to() {
    let mut attributes = no_attributes();
    attributes[0] = [0.0, 4.0, -9.0, 0.0];
    let on = |attributes: &[[f32; 4]; 16], ilu, swizzle| {
        let slot = Slot {
            ilu,
            c: swizzled(input(), swizzle),
            out_mux: 1,
            o_mask: 15,
            last: true,
            ..BLANK
        };
        run(&[slot], &[], attributes).unwrap()[0]
    };
    assert_eq!(on(&attributes, RCP, [1, 0, 0, 0]), [0.25; 4]);
    assert_eq!(on(&attributes, RSQ, [2, 0, 0, 0]), [1.0 / 3.0; 4]);
    assert_eq!(on(&attributes, RSQ, [0, 0, 0, 0]), [f32::INFINITY; 4]);
    // RCC keeps the magnitude of the reciprocal inside [2^-64, 2^64] and its sign.
    assert_eq!(on(&attributes, RCC, [0, 0, 0, 0]), [1.844_674_4e19; 4]);
    assert_eq!(on(&attributes, RCC, [1, 0, 0, 0]), [0.25; 4]);
    // EXP of 4 is (2^4, 0, 2^4, 1); LOG of 12 is (3, 1.5, log2 12, 1).
    assert_eq!(on(&attributes, EXP, [1, 0, 0, 0]), [16.0, 0.0, 16.0, 1.0]);
    attributes[0][3] = 12.0;
    let log = on(&attributes, LOG, [3, 0, 0, 0]);
    assert_eq!((log[0], log[1], log[3]), (3.0, 1.5, 1.0));
    assert!((log[2] - 12f32.log2()).abs() < 1e-6);
    attributes[0][3] = 0.0;
    assert_eq!(on(&attributes, LOG, [3, 0, 0, 0]), [f32::NEG_INFINITY, 1.0, f32::NEG_INFINITY, 1.0]);
}

#[test]
fn lit_makes_the_lighting_coefficients() {
    let mut attributes = no_attributes();
    // N.L = 0.5, N.H = 0.25, power 2
    attributes[0] = [0.5, 0.25, 0.0, 2.0];
    let slot = Slot { ilu: LIT, c: input(), out_mux: 1, o_mask: 15, last: true, ..BLANK };
    assert_eq!(run(&[slot], &[], &attributes).unwrap()[0], [1.0, 0.5, 0.0625, 1.0]);
    // A back-facing light gives no specular term; a negative N.H counts as zero.
    attributes[0] = [-0.5, 0.25, 0.0, 2.0];
    assert_eq!(run(&[slot], &[], &attributes).unwrap()[0], [1.0, 0.0, 0.0, 1.0]);
    // 0 to the power 0 is 1.
    attributes[0] = [0.5, 0.0, 0.0, 0.0];
    assert_eq!(run(&[slot], &[], &attributes).unwrap()[0], [1.0, 0.5, 1.0, 1.0]);
}

#[test]
fn a_mac_and_an_ilu_in_one_slot_read_the_same_inputs_and_write_r1_and_the_named_temporary() {
    let mut attributes = no_attributes();
    attributes[0] = [4.0, 0.0, 0.0, 0.0];
    // MOV R2, v0 and RCP R1 alongside, then both read back through the output.
    let program = [
        Slot {
            mac: MOV,
            a: input(),
            ilu: RCP,
            c: input(),
            out_r: 2,
            mac_mask: 15,
            ilu_mask: 15,
            ..BLANK
        },
        Slot { mac: ADD, a: temp(2), c: temp(1), o_mask: 15, last: true, ..BLANK },
    ];
    // R2 = [4, 0, 0, 0] (the MAC) plus R1 = [0.25; 4] (the ILU, paired with a MAC, goes to R1).
    assert_eq!(run(&program, &[], &attributes).unwrap()[0], [4.25, 0.25, 0.25, 0.25]);
}

#[test]
fn a_mac_aimed_at_r1_gives_way_to_the_ilu_beside_it() {
    let mut attributes = no_attributes();
    attributes[0] = [4.0, 9.0, 9.0, 9.0];
    let program = [
        Slot {
            mac: MOV,
            a: input(),
            ilu: RCP,
            c: input(),
            out_r: 1,
            mac_mask: 15,
            ilu_mask: 8,
            ..BLANK
        },
        Slot { mac: MOV, a: temp(1), o_mask: 15, last: true, ..BLANK },
    ];
    // R1 got only the ILU's x (0.25); the MAC's write to R1 was dropped.
    assert_eq!(run(&program, &[], &attributes).unwrap()[0], [0.25, 0.0, 0.0, 0.0]);
}

#[test]
fn an_ilu_alone_writes_the_temporary_the_slot_names() {
    let mut attributes = no_attributes();
    attributes[0] = [8.0, 0.0, 0.0, 0.0];
    let program = [
        Slot { ilu: RCP, c: input(), out_r: 5, ilu_mask: 15, ..BLANK },
        Slot { mac: MOV, a: temp(5), o_mask: 15, last: true, ..BLANK },
    ];
    assert_eq!(run(&program, &[], &attributes).unwrap()[0], [0.125; 4]);
}

#[test]
fn arl_addresses_the_constants_relative_to_a0() {
    let consts: Vec<[f32; 4]> = (0..8).map(|i| [i as f32; 4]).collect();
    let mut attributes = no_attributes();
    attributes[0] = [2.0, 0.0, 0.0, 0.0];
    let program = [
        Slot { mac: ARL, a: input(), ..BLANK },
        Slot { mac: MOV, a: constant(), constant: 3, relative: true, o_mask: 15, last: true, ..BLANK },
    ];
    assert_eq!(run(&program, &consts, &attributes).unwrap()[0], [5.0; 4]);
    // Without the relative bit the constant is the one named; one past the memory reads zero.
    let plain = Slot { relative: false, ..program[1] };
    assert_eq!(run(&[program[0], plain], &consts, &attributes).unwrap()[0], [3.0; 4]);
    let far = Slot { constant: 200, relative: true, ..program[1] };
    assert_eq!(run(&[program[0], far], &consts, &attributes).unwrap()[0], [0.0; 4]);
    // The bias keeps 16.9999 from flooring to 16.
    attributes[0][0] = 16.9999;
    let consts: Vec<[f32; 4]> = (0..24).map(|i| [i as f32; 4]).collect();
    let slot = Slot { constant: 0, ..program[1] };
    assert_eq!(run(&[program[0], slot], &consts, &attributes).unwrap()[0], [17.0; 4]);
}

#[test]
fn r12_is_the_position_output_by_another_name() {
    let mut attributes = no_attributes();
    attributes[0] = [1.0, 2.0, 3.0, 4.0];
    let program = [
        Slot { mac: MOV, a: input(), out_r: 12, mac_mask: 15, ..BLANK },
        // Read R12 back into the diffuse output.
        Slot { mac: MOV, a: temp(12), o_mask: 15, out_address: 3, last: true, ..BLANK },
    ];
    let out = run(&program, &[], &attributes).unwrap();
    assert_eq!(out[output::POSITION], [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(out[output::DIFFUSE], [1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn outputs_land_in_their_registers_and_unknown_ones_and_constant_writes_stop() {
    let mut attributes = no_attributes();
    attributes[0] = [1.0, 2.0, 3.0, 4.0];
    for (address, register) in [(3, 3), (4, 4), (5, 5), (6, 6), (7, 7), (8, 8), (9, 9), (12, 12)] {
        let slot = Slot { mac: MOV, a: input(), o_mask: 15, out_address: address, last: true, ..BLANK };
        let out = run(&[slot], &[], &attributes).unwrap();
        assert_eq!(out[register], [1.0, 2.0, 3.0, 4.0], "output {address}");
    }
    let unknown = Slot { mac: MOV, a: input(), o_mask: 15, out_address: 1, last: true, ..BLANK };
    assert_eq!(
        run(&[unknown], &[], &attributes),
        Err(Error::OutputRegister { slot: 0, register: 1 })
    );
    let constant_write = Slot { orb: 0, ..unknown };
    assert_eq!(run(&[constant_write], &[], &attributes), Err(Error::ConstantWrite { slot: 0 }));
    // The output multiplexer cannot take a NOP's result.
    let nothing = Slot { out_mux: 1, ..pass_through() };
    assert_eq!(run(&[nothing], &[], &attributes), Err(Error::OutputSource { slot: 0 }));
    let high = Slot { mac: MOV, a: input(), out_r: 13, mac_mask: 15, ..BLANK };
    assert_eq!(
        run(&[high, pass_through()], &[], &attributes),
        Err(Error::TemporaryRegister { slot: 0, register: 13 })
    );
}
