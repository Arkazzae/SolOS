//! How fast the bare interpreter is: a loop of register arithmetic, one of loads and stores, and a mix, each run in
//! RAM on a machine with nothing else going on. Prints million instructions a second (one cycle each here).
//!
//!     cargo run --release -p dreamcast --example sh4-bench

use dreamcast::cpu::Bus;
use dreamcast::Dreamcast;

fn run(name: &str, code: &[u16]) {
    let mut dc = Dreamcast::new();
    for (i, op) in code.iter().enumerate() {
        dc.m.write16(0x8C01_0000 + 2 * i as u32, *op).unwrap();
    }
    dc.cpu.enter_game();
    dc.cpu.pc = 0x8C01_0000;
    dc.cpu.r[4] = 0x8C02_0000;
    let cycles = 300_000_000;
    let started = std::time::Instant::now();
    dc.run(cycles);
    let secs = started.elapsed().as_secs_f64();
    println!("{name:<28} {:6.1} million instructions a second", dc.m.cycles as f64 / secs / 1e6);
}

fn main() {
    // add #1,r0 / add #1,r1 / bra back / nop (delay slot)
    run("register arithmetic", &[0x7001, 0x7101, 0xAFFC, 0x0009]);
    // mov.l @r4,r0 / add #1,r0 / mov.l r0,@r4 / bra back / nop
    run("loads and stores", &[0x6042, 0x7001, 0x2402, 0xAFFB, 0x0009]);
    // mov.l @r4,r0 / mov.l r0,@r4 / add r0,r1 / shll r1 / cmp/eq r0,r1 / bra back / nop
    run("loads, stores and ALU", &[0x6042, 0x2402, 0x310C, 0x4100, 0x3100, 0xAFFA, 0x0009]);
    // fadd fr1,fr0 / fmul fr1,fr0 / bra back / nop
    run("float add and multiply", &[0xF010, 0xF012, 0xAFFC, 0x0009]);
    // fipr fv4,fv0 / fadd / bra back / nop
    run("dot products (fipr)", &[0xF1ED, 0xF010, 0xAFFC, 0x0009]);
    // ftrv xmtrx,fv0 / fadd / bra back / nop
    run("matrix times vector (ftrv)", &[0xF1FD, 0xF010, 0xAFFC, 0x0009]);
}
