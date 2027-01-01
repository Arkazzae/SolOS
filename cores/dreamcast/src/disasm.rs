//! An SH-4 disassembler, for traces and for reading what a program is waiting for. The syntax is the GNU
//! assembler's; a PC-relative load shows the word it loads when the caller can read memory.

fn reg(n: u32) -> String {
    format!("r{n}")
}

/// Disassembles `op` found at `pc`. `read32` reads memory for the literal a PC-relative load takes.
pub fn disassemble(op: u16, pc: u32, mut read32: impl FnMut(u32) -> Option<u32>) -> String {
    let op = op as u32;
    let n = (op >> 8) & 15;
    let m = (op >> 4) & 15;
    let d4 = op & 15;
    let d8 = op & 0xFF;
    let simm = op as i8 as i32;
    let (rn, rm) = (reg(n), reg(m));
    let target8 = pc.wrapping_add(4).wrapping_add((simm * 2) as u32);
    let target12 = pc.wrapping_add(4).wrapping_add((((op << 20) as i32) >> 19) as u32);
    let mut lit = |addr: u32, word: bool| -> String {
        let v = if word { read32(addr & !3).map(|w| if addr & 2 != 0 { (w >> 16) as i16 as i32 as u32 } else { w as u16 as i16 as i32 as u32 }) } else { read32(addr) };
        v.map(|v| format!(" ! =0x{v:08x}")).unwrap_or_default()
    };
    match op >> 12 {
        0x0 => match op & 15 {
            0x2 => {
                let c = match m {
                    0 => "sr",
                    1 => "gbr",
                    2 => "vbr",
                    3 => "ssr",
                    4 => "spc",
                    8..=15 => return format!("stc r{}_bank,{rn}", m & 7),
                    _ => return unknown(op),
                };
                format!("stc {c},{rn}")
            }
            0x3 => match m {
                0 => format!("bsrf {rn}"),
                2 => format!("braf {rn}"),
                8 => format!("pref @{rn}"),
                9 => format!("ocbi @{rn}"),
                10 => format!("ocbp @{rn}"),
                11 => format!("ocbwb @{rn}"),
                12 => format!("movca.l r0,@{rn}"),
                _ => unknown(op),
            },
            0x4 => format!("mov.b {rm},@(r0,{rn})"),
            0x5 => format!("mov.w {rm},@(r0,{rn})"),
            0x6 => format!("mov.l {rm},@(r0,{rn})"),
            0x7 => format!("mul.l {rm},{rn}"),
            0x8 => match m {
                0 => "clrt".into(),
                1 => "sett".into(),
                2 => "clrmac".into(),
                3 => "ldtlb".into(),
                4 => "clrs".into(),
                5 => "sets".into(),
                _ => unknown(op),
            },
            0x9 => match m {
                0 => "nop".into(),
                1 => "div0u".into(),
                2 => format!("movt {rn}"),
                _ => unknown(op),
            },
            0xA => {
                let s = match m {
                    0 => "mach",
                    1 => "macl",
                    2 => "pr",
                    3 => "sgr",
                    5 => "fpul",
                    6 => "fpscr",
                    15 => return format!("stc dbr,{rn}"),
                    _ => return unknown(op),
                };
                format!("sts {s},{rn}")
            }
            0xB => match m {
                0 => "rts".into(),
                1 => "sleep".into(),
                2 => "rte".into(),
                3 => "brk".into(),
                _ => unknown(op),
            },
            0xC => format!("mov.b @(r0,{rm}),{rn}"),
            0xD => format!("mov.w @(r0,{rm}),{rn}"),
            0xE => format!("mov.l @(r0,{rm}),{rn}"),
            _ => format!("mac.l @{rm}+,@{rn}+"),
        },
        0x1 => format!("mov.l {rm},@({},{rn})", d4 * 4),
        0x2 => match d4 {
            0 => format!("mov.b {rm},@{rn}"),
            1 => format!("mov.w {rm},@{rn}"),
            2 => format!("mov.l {rm},@{rn}"),
            4 => format!("mov.b {rm},@-{rn}"),
            5 => format!("mov.w {rm},@-{rn}"),
            6 => format!("mov.l {rm},@-{rn}"),
            7 => format!("div0s {rm},{rn}"),
            8 => format!("tst {rm},{rn}"),
            9 => format!("and {rm},{rn}"),
            10 => format!("xor {rm},{rn}"),
            11 => format!("or {rm},{rn}"),
            12 => format!("cmp/str {rm},{rn}"),
            13 => format!("xtrct {rm},{rn}"),
            14 => format!("mulu.w {rm},{rn}"),
            15 => format!("muls.w {rm},{rn}"),
            _ => unknown(op),
        },
        0x3 => {
            let name = match d4 {
                0 => "cmp/eq",
                2 => "cmp/hs",
                3 => "cmp/ge",
                4 => "div1",
                5 => "dmulu.l",
                6 => "cmp/hi",
                7 => "cmp/gt",
                8 => "sub",
                10 => "subc",
                11 => "subv",
                12 => "add",
                13 => "dmuls.l",
                14 => "addc",
                15 => "addv",
                _ => return unknown(op),
            };
            format!("{name} {rm},{rn}")
        }
        0x4 => disassemble4(op, &rn, &rm),
        0x5 => format!("mov.l @({},{rm}),{rn}", d4 * 4),
        0x6 => match d4 {
                0 => format!("mov.b @{rm},{rn}"),
                1 => format!("mov.w @{rm},{rn}"),
                2 => format!("mov.l @{rm},{rn}"),
                3 => format!("mov {rm},{rn}"),
                4 => format!("mov.b @{rm}+,{rn}"),
                5 => format!("mov.w @{rm}+,{rn}"),
                6 => format!("mov.l @{rm}+,{rn}"),
                7 => format!("not {rm},{rn}"),
                8 => format!("swap.b {rm},{rn}"),
                9 => format!("swap.w {rm},{rn}"),
                10 => format!("negc {rm},{rn}"),
                11 => format!("neg {rm},{rn}"),
                12 => format!("extu.b {rm},{rn}"),
                13 => format!("extu.w {rm},{rn}"),
                14 => format!("exts.b {rm},{rn}"),
                _ => format!("exts.w {rm},{rn}"),
        },
        0x7 => format!("add #{simm},{rn}"),
        0x8 => match n {
            0 => format!("mov.b r0,@({d4},{rm})"),
            1 => format!("mov.w r0,@({},{rm})", d4 * 2),
            4 => format!("mov.b @({d4},{rm}),r0"),
            5 => format!("mov.w @({},{rm}),r0", d4 * 2),
            8 => format!("cmp/eq #{simm},r0"),
            9 => format!("bt 0x{target8:08x}"),
            11 => format!("bf 0x{target8:08x}"),
            13 => format!("bt/s 0x{target8:08x}"),
            15 => format!("bf/s 0x{target8:08x}"),
            _ => unknown(op),
        },
        0x9 => {
            let addr = pc.wrapping_add(4).wrapping_add(d8 * 2);
            format!("mov.w @(0x{addr:x},pc),{rn}{}", lit(addr, true))
        }
        0xA => format!("bra 0x{target12:08x}"),
        0xB => format!("bsr 0x{target12:08x}"),
        0xC => match n {
            0 => format!("mov.b r0,@({d8},gbr)"),
            1 => format!("mov.w r0,@({},gbr)", d8 * 2),
            2 => format!("mov.l r0,@({},gbr)", d8 * 4),
            3 => format!("trapa #{d8}"),
            4 => format!("mov.b @({d8},gbr),r0"),
            5 => format!("mov.w @({},gbr),r0", d8 * 2),
            6 => format!("mov.l @({},gbr),r0", d8 * 4),
            7 => {
                let addr = (pc & !3).wrapping_add(4).wrapping_add(d8 * 4);
                format!("mova @(0x{addr:x},pc),r0")
            }
            8 => format!("tst #{d8},r0"),
            9 => format!("and #{d8},r0"),
            10 => format!("xor #{d8},r0"),
            11 => format!("or #{d8},r0"),
            12 => format!("tst.b #{d8},@(r0,gbr)"),
            13 => format!("and.b #{d8},@(r0,gbr)"),
            14 => format!("xor.b #{d8},@(r0,gbr)"),
            _ => format!("or.b #{d8},@(r0,gbr)"),
        },
        0xD => {
            let addr = (pc & !3).wrapping_add(4).wrapping_add(d8 * 4);
            format!("mov.l @(0x{addr:x},pc),{rn}{}", lit(addr, false))
        }
        0xE => format!("mov #{simm},{rn}"),
        _ => disassemble_fpu(op),
    }
}

fn unknown(op: u32) -> String {
    format!(".word 0x{op:04x}")
}

fn disassemble4(op: u32, rn: &str, rm: &str) -> String {
    let n = (op >> 8) & 15;
    let m = (op >> 4) & 15;
    let low = op & 0xFF;
    let simple = match low {
        0x00 => "shll",
        0x01 => "shlr",
        0x04 => "rotl",
        0x05 => "rotr",
        0x08 => "shll2",
        0x09 => "shlr2",
        0x10 => "dt",
        0x11 => "cmp/pz",
        0x15 => "cmp/pl",
        0x18 => "shll8",
        0x19 => "shlr8",
        0x20 => "shal",
        0x21 => "shar",
        0x24 => "rotcl",
        0x25 => "rotcr",
        0x28 => "shll16",
        0x29 => "shlr16",
        _ => "",
    };
    if !simple.is_empty() {
        return format!("{simple} {rn}");
    }
    let sys = |code: u32| match code {
        0x0 => "mach",
        0x1 => "macl",
        0x2 => "pr",
        0x5 => "fpul",
        0x6 => "fpscr",
        _ => "?",
    };
    let ctl = |code: u32| match code {
        0x0 => "sr",
        0x1 => "gbr",
        0x2 => "vbr",
        0x3 => "ssr",
        0x4 => "spc",
        _ => "?",
    };
    match low {
        0x0B => format!("jsr @{rn}"),
        0x2B => format!("jmp @{rn}"),
        0x1B => format!("tas.b @{rn}"),
        0x02 | 0x12 | 0x22 | 0x52 | 0x62 => format!("sts.l {},@-{rn}", sys(m)),
        0x06 | 0x16 | 0x26 | 0x56 | 0x66 => format!("lds.l @{rn}+,{}", sys(m)),
        0x0A | 0x1A | 0x2A | 0x5A | 0x6A => format!("lds {rn},{}", sys(m)),
        0x03 | 0x13 | 0x23 | 0x33 | 0x43 => format!("stc.l {},@-{rn}", ctl(m)),
        0x07 | 0x17 | 0x27 | 0x37 | 0x47 => format!("ldc.l @{rn}+,{}", ctl(m)),
        0x0E | 0x1E | 0x2E | 0x3E | 0x4E => format!("ldc {rn},{}", ctl(m)),
        0x32 => format!("stc.l sgr,@-{rn}"),
        0xF2 => format!("stc.l dbr,@-{rn}"),
        0xF6 => format!("ldc.l @{rn}+,dbr"),
        0xFA => format!("ldc {rn},dbr"),
        0x83 | 0x93 | 0xA3 | 0xB3 | 0xC3 | 0xD3 | 0xE3 | 0xF3 => format!("stc.l r{}_bank,@-{rn}", m & 7),
        0x87 | 0x97 | 0xA7 | 0xB7 | 0xC7 | 0xD7 | 0xE7 | 0xF7 => format!("ldc.l @{rn}+,r{}_bank", m & 7),
        0x8E | 0x9E | 0xAE | 0xBE | 0xCE | 0xDE | 0xEE | 0xFE => format!("ldc {rn},r{}_bank", m & 7),
        _ => match op & 15 {
            0xC => format!("shad {rm},{rn}"),
            0xD => format!("shld {rm},{rn}"),
            0xF => format!("mac.w @{rm}+,@{rn}+"),
            _ => {
                let _ = n;
                unknown(op)
            }
        },
    }
}

fn disassemble_fpu(op: u32) -> String {
    let n = (op >> 8) & 15;
    let m = (op >> 4) & 15;
    let (frn, frm) = (format!("fr{n}"), format!("fr{m}"));
    let rn = reg(n);
    let rm = reg(m);
    match op & 15 {
        0 => format!("fadd {frm},{frn}"),
        1 => format!("fsub {frm},{frn}"),
        2 => format!("fmul {frm},{frn}"),
        3 => format!("fdiv {frm},{frn}"),
        4 => format!("fcmp/eq {frm},{frn}"),
        5 => format!("fcmp/gt {frm},{frn}"),
        6 => format!("fmov.s @(r0,{rm}),{frn}"),
        7 => format!("fmov.s {frm},@(r0,{rn})"),
        8 => format!("fmov.s @{rm},{frn}"),
        9 => format!("fmov.s @{rm}+,{frn}"),
        10 => format!("fmov.s {frm},@{rn}"),
        11 => format!("fmov.s {frm},@-{rn}"),
        12 => format!("fmov {frm},{frn}"),
        14 => format!("fmac fr0,{frm},{frn}"),
        _ => match m {
            0 => format!("fsts fpul,{frn}"),
            1 => format!("flds {frn},fpul"),
            2 => format!("float fpul,{frn}"),
            3 => format!("ftrc {frn},fpul"),
            4 => format!("fneg {frn}"),
            5 => format!("fabs {frn}"),
            6 => format!("fsqrt {frn}"),
            7 => format!("fsrra {frn}"),
            8 => format!("fldi0 {frn}"),
            9 => format!("fldi1 {frn}"),
            10 => format!("fcnvsd fpul,dr{}", n & 14),
            11 => format!("fcnvds dr{},fpul", n & 14),
            14 => format!("fipr fv{},fv{}", (n & 3) * 4, (n >> 2) * 4),
            15 => match n {
                3 => "fschg".into(),
                11 => "frchg".into(),
                _ if n & 1 == 0 => format!("fsca fpul,dr{}", n & 14),
                _ if n & 3 == 1 => format!("ftrv xmtrx,fv{}", (n >> 2) * 4),
                _ => unknown(op),
            },
            _ => unknown(op),
        },
    }
}
