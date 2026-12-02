//! Lists a sound card's mixer controls and their values (solui::mixer), as the handheld's volume
//! finds them, or sets one: `cargo run --example mixer [CARD-ID [CONTROL VALUE]]`.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mixer = solui::mixer::Mixer::open_card(args.first().map_or("", |c| c.as_str())).expect("the card");
    if let [_, control, value] = args.as_slice() {
        mixer.set(control, value.parse().expect("a number")).expect("set");
        println!("{control}: {:?}", mixer.get(control).expect("read back"));
        return;
    }
    for name in mixer.names().expect("its controls") {
        match (mixer.range(&name), mixer.get(&name)) {
            (Ok(r), Ok(v)) => println!("{name}: {v:?} in {}..={}", r.min, r.max),
            (Err(e), _) | (_, Err(e)) => println!("{name}: {e}"),
        }
    }
}
