# PlayStation 2

PS2 emulation is experimental. The EE and IOP run in software. Some games stop
during boot or run well below real time with gaps in the audio. The core boots
the program directly and uses built-in system services.

On a Pi 5, two runs of the first 1,980 fields of Mister Mosquito averaged
27.8 and 28.1 fields/s. The last 60 fields, at the title screen, ran at
2.53 and 2.55 fields/s. The vector unit caches arithmetic decoding and
merges masked writes in a single register update. The measured improvement
is small, and these boot measurements do not predict in-game speed.

## Playing

Put a PS2 ISO, CHD v5 disc image or standalone MIPS ELF in `/games/ps2`.
On the console you can also run `solhost ps2 /games/ps2/Title.iso`.
In the browser use **Add games**. The importer looks for the `BOOT2` entry in
`SYSTEM.CNF` to distinguish a PS2 ISO from a PlayStation CD. DVD imports use
bounded reads. Leave room in browser storage for the disc and several large saves.

Use a standard controller. The face buttons follow the positions of Cross, Circle,
Square and Triangle. In the browser Z/X/A/S press those buttons, arrows operate the
D-pad, I/J/K/L and T/R/G/Y control the sticks, Q/W press L1/R1 and 1/3 press L2/R2.
Enter and Shift are Start and Select.

## Saves

Each profile has one memory card per game in port 1. Its raw `.ps2` image
has 16,384 pages of 528 bytes each, including spare bytes (8,650,752 bytes).
A manual state or Quick Resume restores the card as it was at that point.
Keep the same game image available. The read-only disc stays outside the snapshot.

## Graphics and video

The GS supports automatic mipmap addresses for the first three levels when
MTBA is enabled at the time of a TEX0 write. Both drawing contexts accept
explicit mipmap addresses for levels 1 through 6.

The IPU handles bitstream lookahead, fixed-length reads (FDEC) and
quantization table uploads (SETIQ). If a read is waiting for input, a saved
state keeps the pending command and FIFO contents. MPEG picture decoding
is still incomplete, so games can stall during movies.

## Tests

Run `cargo test --locked -p ps2 --features chd` and
`cargo test --locked -p solhost --bin solhost core::ps2`. The
[browser tests](web.md) run a small ELF and verify that the manual slot and Quick
Resume both recover a memory card after its contents change.
