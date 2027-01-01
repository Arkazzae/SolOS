//! Shared command-line syntax for Xbox pad input.
use xbox::ohci::Pad;

pub fn pad_state(text: &str) -> Result<Pad, String> {
    const DIGITAL: [&str; 8] = ["up", "down", "left", "right", "start", "back", "l3", "r3"];
    const PRESSURE: [&str; 8] = ["a", "b", "x", "y", "black", "white", "lt", "rt"];
    let mut pad = Pad::default();
    let text = text.to_ascii_lowercase();
    let mask = match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => text.parse(),
    };
    if let Ok(mask) = mask {
        pad.buttons = u8::try_from(mask)
            .map_err(|_| "pad buttons must be 0..=255")?
            .into();
        return Ok(pad);
    }
    for token in text.split('+') {
        let (name, value) = match token.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (token, None),
        };
        if let Some(bit) = DIGITAL.iter().position(|&key| key == name) {
            if value.is_some() {
                return Err(format!("digital button {name} does not take a value"));
            }
            pad.buttons |= 1 << bit;
        } else if let Some(index) = PRESSURE.iter().position(|&key| key == name) {
            pad.analog[index] = value
                .unwrap_or("255")
                .parse()
                .map_err(|_| format!("pressure for {name} must be 0..=255"))?;
        } else {
            let axis = match name {
                "lx" => &mut pad.left[0],
                "ly" => &mut pad.left[1],
                "rx" => &mut pad.right[0],
                "ry" => &mut pad.right[1],
                _ => return Err(format!("unknown pad control '{name}' (see --help)")),
            };
            *axis = value
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| format!("{name} requires a value in -32768..=32767"))?;
        }
    }
    Ok(pad)
}
