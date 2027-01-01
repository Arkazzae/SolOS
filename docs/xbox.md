# Original Xbox

This experimental core runs x86 code with emulated kernel services, an NV2A
software renderer, audio and one XID controller. Compatibility varies by title.
A game may stop at boot or run slowly enough for sound to break up.

## Playing

Put a standalone `.xbe` or an Xbox `.iso` or `.xiso` in `/games/xbox`.
Run `solhost xbox /games/xbox/Title.iso` or select the game in the library.
For games that read other files, use a disc containing `default.xbe` and its data.

In the browser choose **Add games**. The importer checks both XDVDFS signatures
on the game partition. Large discs need enough storage for the whole image plus
saves. If a private window runs out of space, try a normal browser profile.

Use A/B/X/Y on a standard controller. In the browser Z/X/A/S press those
buttons. The arrows control the D-pad and I/J/K/L and T/R/G/Y control the sticks.
Q/W are White and Black, 1/3 operate the triggers, Enter is Start and Shift is Back.

## Saves

The game writes to its own E: volume in each profile. Sol backs up that volume
as a single file. Manual states and Quick Resume restore the volume as it was
when the state was taken. Keep the original game mounted when resuming.

## Tests

Run `cargo test --locked -p xbox` and `cargo test --locked -p solhost --bin solhost core::xbox`.
On Linux with x86 GCC and GNU binutils, `cargo test --release -p xbox --test beacon -- --ignored`
builds a small homebrew game and tests play, resume and a cold boot with saved data.
The [browser tests](web.md) generate a tiny XBE that changes the first displayed pixel
between fields to distinguish a restored session from a reboot.
