# Trying the experimental systems

Run this from a checkout with Node 24. It generates 13 interactive programs from
[code in this repository](../web/tools/homebrew.ts). The directory must be new.

```sh
node web/tools/check-resume.ts --homebrew sol-demo
```

Open individual files from `sol-demo/games/` with **Add games** in the browser.
On the console, copy the system folders **inside** that directory to the games
partition. If you already use an alias such as `32x` for `mars`, place the file
in the existing folder. The console shows a system once its folder contains a game.

All programs use the bottom face button (**Z** on the keyboard) except the two
marked **Start** (**Enter**). Hold the button while watching the display.
The 3DS touch test uses the lower screen. The Wii test uses the controller
ports, with no motion controls.

| System | Folder | Program | What to look for |
|---|---|---|---|
| [SG-1000](sms.md) | `sg1000` | `.sg` | The red backdrop turns green. |
| [SuperGrafx](pce.md) | `sgx` | `.sgx` | **Start** changes the backdrop from blue to red. |
| [Atari 2600](a2600.md) | `a2600` | `.a26` | Fire holds the striped display's background green. |
| [Sega CD](segacd.md) | `segacd` | `.scd` | Steer the ship with the D-pad. B changes the ship's colour and engine pitch. |
| [32X](mars.md) | `mars` | `.32x` | The orange planet turns turquoise and the tone rises. |
| [PC Engine CD](pcecd.md) | `pcecd` | `.pcecd` | **Start** changes the background to red after a sector read. |
| [Neo Geo AES](neogeo.md) | `neogeo` | `.neo` | Move the sun with the D-pad. A changes the sky. |
| [Atari 7800](a7800.md) | `a7800` | `.a78` | The markers move with the controllers. Fire turns the background green. |
| [Atari Lynx](lynx.md) | `lynx` | `.lyx` | The sky behind the rocket turns red. |
| [WonderSwan](ws.md) | `ws` | `.ws` | The scene switches to night. |
| [Virtual Boy](vb.md) | `vb` | `.vb` | The red planet brightens in the left-eye view. |
| [Nintendo 3DS](n3ds.md) | `n3ds` | `.3dsx` | B changes the upper screen. Touch the lower screen to light up the radar. |
| [Wii](wii.md) | `wii` | `.dol` | A switches the lighthouse scene from night to dawn. |

To try persistence, save a manual slot, return to the library and reopen the same
entry with Quick Resume. Then load the manual slot. Several of the programs
sample the pad continuously and return to their resting colours as soon as the
button is released. The stored preview shows the captured frame.

## Reproducing the checks

These programs exercise specific hardware paths. A passing test establishes
support for that program only. See each system's documentation for the implemented
instructions, formats, unsupported devices and timing limits.

- `pnpm test` from `web/` runs the browser tests in Chromium with the WebAssembly
  build. The tests import each program, apply input, save and reopen the game
  and check output and persistence.
- `node web/tools/check.ts --homebrew 110` from the repository root compares
  hashes of the video and audio streams, the last frame dimensions and the
  serialized state lengths on native Rust and WebAssembly. Both runs hold
  Start for six frames beginning at frame 100.
- The [host checks](host.md#tools-and-verification) run three separate processes
  for each program. When a WebAssembly reference is supplied, all four snapshots
  for each program must match the uninterrupted reference byte for byte.
