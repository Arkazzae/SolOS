//! Plays an SPC file on this core's sound CPU and DSP into a WAV, for
//! comparing the DSP with other players:
//! play-spc FILE.spc SECONDS OUT.wav [WRITES]
//! WRITES gets the sound CPU's DSP register and RAM writes with their clocks
//! (snes::render_spc_with_writes), to replay into another DSP.
use std::io::Write;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (spc, seconds, out, writes) = match args.as_slice() {
        [spc, seconds, out] => (spc, seconds, out, None),
        [spc, seconds, out, writes] => (spc, seconds, out, Some(writes)),
        _ => return Err("usage: play-spc FILE.spc SECONDS OUT.wav [WRITES]".into()),
    };
    let file = std::fs::read(spc)?;
    let seconds: f64 = seconds.parse()?;
    let pairs = (seconds * f64::from(snes::SAMPLE_HZ)) as usize;
    let (samples, log) = snes::render_spc_with_writes(&file, pairs, writes.is_some()).ok_or("not an SPC file")?;
    if let Some(path) = writes {
        std::fs::write(path, log)?;
    }
    let mut wav = std::io::BufWriter::new(std::fs::File::create(out)?);
    let bytes = (samples.len() * 2) as u32;
    wav.write_all(b"RIFF")?;
    wav.write_all(&(36 + bytes).to_le_bytes())?;
    wav.write_all(b"WAVEfmt ")?;
    wav.write_all(&16u32.to_le_bytes())?;
    wav.write_all(&[1, 0, 2, 0])?;
    wav.write_all(&snes::SAMPLE_HZ.to_le_bytes())?;
    wav.write_all(&(snes::SAMPLE_HZ * 4).to_le_bytes())?;
    wav.write_all(&[4, 0, 16, 0])?;
    wav.write_all(b"data")?;
    wav.write_all(&bytes.to_le_bytes())?;
    for s in samples {
        wav.write_all(&s.to_le_bytes())?;
    }
    Ok(())
}
