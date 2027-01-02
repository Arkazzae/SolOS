//! Writes the Sega 8-bit diagnostic cartridges used in the core tests.
#[path = "../tests/support/mod.rs"]
mod support;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(sms), Some(gg)) = (args.next(), args.next()) else {
        return Err("usage: make-sms-test-rom OUT.sms OUT.gg [OUT.sg]".into());
    };
    std::fs::write(sms, support::sms_rom())?;
    std::fs::write(gg, support::gg_rom())?;
    if let Some(sg) = args.next() {
        std::fs::write(sg, support::sg_rom())?;
    }
    Ok(())
}
