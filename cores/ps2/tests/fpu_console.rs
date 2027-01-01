//! Numeric observations from public PS2 captures; the fixture contains no
//! emulator or capture-program implementation. Missing FCR31 measurements are
//! deliberately unchecked, rather than inferred from this emulator.
use ps2::fpu::Fpu;

#[test]
fn hardware_capture_results_and_recorded_fcr31_bits() {
    let mut cases = 0;
    let mut measured_flags = 0;
    for (line, text) in include_str!("data/fpu-console.tsv").lines().enumerate() {
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let row: Vec<u32> = text
            .split('\t')
            .map(|word| {
                u32::from_str_radix(word, 16).unwrap_or_else(|_| {
                    panic!(
                        "fixture line {}: invalid hexadecimal word {word:?}",
                        line + 1
                    )
                })
            })
            .collect();
        assert_eq!(row.len(), 8, "fixture line {}", line + 1);
        let (function, fs, ft, acc, expected, fcr31, mask, destination) = (
            row[0], row[1], row[2], row[3], row[4], row[5], row[6], row[7],
        );
        assert!(
            function <= 63 && destination <= 1,
            "fixture line {}",
            line + 1
        );
        assert_eq!(
            fcr31 & !mask,
            0,
            "unmeasured flags in fixture line {}",
            line + 1
        );
        let mut fpu = Fpu::default();
        fpu.r[1] = fs;
        fpu.r[2] = ft;
        fpu.set_acc(acc);
        let instruction = (17 << 26) | (16 << 21) | (2 << 16) | (1 << 11) | (3 << 6) | function;
        fpu.execute(instruction)
            .unwrap_or_else(|error| panic!("fixture line {}: {error}", line + 1));
        let actual = if destination == 1 { fpu.acc } else { fpu.r[3] };
        assert_eq!(
            actual,
            expected,
            "fixture line {}: function {function:02x}, fs {fs:08x}, ft {ft:08x}, acc {acc:08x}",
            line + 1
        );
        if mask != 0 {
            assert_eq!(
                fpu.read_control(31).unwrap() & mask,
                fcr31,
                "fixture line {}: FCR31 masked with {mask:08x}",
                line + 1
            );
            measured_flags += 1;
        }
        cases += 1;
    }
    assert_eq!(cases, 390, "the complete imported capture subset must run");
    assert_eq!(
        measured_flags, 129,
        "only rows with published flag measurements are checked"
    );
}
