# Standalone ATRAC service

This module implements stateful `sceAtrac3plus` HLE for ordinary RIFF/WAVE
ATRAC3 and ATRAC3Plus. The core parses guest metadata and manages guest
buffers. The codec itself comes through `mpeg::decoder::DecoderFactory`;
the core opens no files and starts no processes. No decoder is in the tree
yet: the FFmpeg helper that used to fill this seam was removed with the
project's C code, and an own Rust ATRAC3/ATRAC3plus decoder is to plug in here.

Attach a factory through `Psp::attach_atrac_decoder`. Open IDs prevent factory
replacement. Decoder absence or unsupported behavior is an explicit host
error. A guest decode error is returned only when the real codec rejects
input; no silent PCM is substituted.

## Implemented behavior

* Six resource units, sequential Plus-first IDs, Plus cost two units and
  ATRAC3 cost one. Reinit while any ID is open returns Busy. An oversized
  request really clears the previous pool and retains the prefix that fits
  before returning NoMemory; it is deliberately not transactional.
* Get/Release ID; SetData and SetHalfwayBuffer with their AndGetID variants;
  ordinary metadata queries; DecodeData; GetStreamDataInfo and AddStreamData.
* Full, partially loaded linear, and nonlooping ring input. The ring uses
  actual guest RAM, copies the initial trailing fraction as firmware does,
  exposes real contiguous writable spans, and submits each raw block once.
* Codec priming and `fact` clipping: 1024 samples/block plus delay 69 for
  ATRAC3, 2048 plus delay 368 for Plus. Zero fact offset normalizes to one
  block. Decode returns actual interleaved signed16 PCM and sample counts.
* Actual codec drain at the last frame; reset/replay and nonzero seek for
  resident linear input, warming the required one/two frames of history.
* Loops (SetLoopNum, smpl loop points), resident or streamed. A streamed loop
  that ends where the samples do refills the ring from the loop's start. One
  with data after its end is firmware's loop with a trailer: the ring holds
  the file only up to the loop's end (its loading wraps there whatever the
  loop count), IsSecondBufferNeeded says 1, GetSecondBufferInfo gives the
  trailer's file offset and length, and SetSecondBuffer takes at least three
  blocks or the whole trailer. After the last pass decoding takes the second
  buffer's whole blocks, then the ring from its start, where the second
  buffer's partial last block is copied for the game to complete.
* GetBufferInfoForResetting and ResetPlayPosition for halfway and streamed
  input: the game writes at least the seek's history and first block (at the
  buffer's start when streaming), or the reset fails with BAD_FIRST_RESET_SIZE
  and changes nothing; a reset sets the loop count back to zero.
* Bad ID/unset state precedence, codec mismatch before payload validation,
  bounded header/chunk parsing, output validation before codec consumption,
  and EOF/NeedData/codec-error output semantics tested against primary facts.

The decode fifth argument is **r8**, not sp+16. PSP EABI supplies its first
eight integer arguments in r4..r11. Tests poison sp+16 to prevent a shared
caller/handler ABI mistake. The stage report records actual primary PRX
instruction words at the call sites, not just a C prototype.

## Explicit limits

This is a functional HLE subset, not a complete firmware replacement or a
PSP DSP precision model. Metadata is bounded to 1 MiB and 4096 records. Ordinary
44.1kHz mono/stereo WAVE metadata is accepted; the real PCM proof covers
stereo ATRAC3 and Plus. Codec output must be exactly one audio frame per
input block with matching rate and channel bounds. Unsupported backpressure,
delayed audio, layouts, or dimensions fail explicitly.

A streamed seek into a loop's trailer, AA3, low-level codec APIs, explicit
mono-output APIs, context retrieval, and internal-error queries are not
implemented. Unsupported imports are not
advertised. Output-channel queries before a real frame establishes the
channel count are explicit Unsupported. PCM/result-pointer overlap is an
explicit boundary, checked using actual backing storage before consuming
codec input, including RAM aliases and translated VRAM views. Arbitrary
native overlap results have not been hardware characterized. A
no-secondary-buffer query returns the real NotNeeded status.

Green tests alone do not establish a game's complete audio path or
playable state.

## Primary facts and independent implementation

* [PSPSDK ATRAC declarations](https://github.com/pspdev/pspsdk/blob/c3da4314d783ac26323e5cdaf8163ac369c2089d/src/atrac3/pspatrac3.h)
  and [NID stubs](https://github.com/pspdev/pspsdk/blob/c3da4314d783ac26323e5cdaf8163ac369c2089d/src/atrac3/sceAtrac3plus.S).
* [Hardware ID/resource results](https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/audio/atrac/ids.expected),
  [header results](https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/audio/atrac/headerfields.expected),
  [decode results](https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/audio/atrac/decode.expected),
  [stream results](https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/audio/atrac/stream.expected),
  and [reset results](https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/audio/atrac/resetpos.expected).
* [uOFW firmware reconstruction](https://github.com/uofw/uofw/blob/28306bb5bd4fcdcc0c1d469bf1f3bdb885dde3e9/src/kd/libatrac3plus/libatrac3plus.c)
  cross-checks metadata/streaming/error entry order. Its own COPYING records
  MIT and inherited PSPSDK BSD notices. No code or emulator algorithm is
  copied into this implementation.
* [PPSSPP's AtracCtx2.cpp](https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/AtracCtx2.cpp),
  written from the firmware, is the behaviour reference for loops with a
  trailer, second buffers and streamed resets (states, sizes, error codes);
  `src/atrac/stream.rs` keeps its own ring model rather than the firmware's
  context fields.

`tests/fixtures/atrac-own.at3` is original synthetic CC0 data, reproducible
with `tools/generate-atrac-fixture.py /tmp/atrac-fixture`. It contains no
recorded audio. Game audio and decoded PCM must not be committed.

GetNextDecodePosition uses the logical file end, not the physical ring
capacity, so a buffer wrap or a temporary need for refill is not reported as
end-of-stream. The pinned hardware stream capture independently confirms a
successful query with curFileOff=0x7eb0, capacity=0x8000, and fileDataEnd=0xb508.

Run the tests with `cargo test --test atrac`.
