# Rewind 2

A ShadowPlay replacement for Windows 11: Alt+Z menu on the left, instant replay, recording and screenshots of the whole
screen, desktop included. Rust, one 1.3 MB exe, no ffmpeg.

**Alpha.** Expect bugs.

| Keys | Does |
|---|---|
| Alt+Z | Open or close the menu |
| Alt+F10 | Save the replay |
| Alt+F9 | Start or stop recording |
| Alt+F1 | Screenshot |
| Alt+Shift+F10 | Replay on or off |
| Ctrl+Alt+M | Microphone on or off |

- Build (macOS or Linux): `rustup target add x86_64-pc-windows-gnu`, put [llvm-mingw](https://github.com/mstorsjo/llvm-mingw)
  on your `PATH`, then `scripts/build.sh`.
- Test: `rewind.exe --selftest DIR`, `--crashtest DIR` and `--ui-shots DIR` need no visible desktop. Judge the files with
  `python scripts/check.py FILE...`.
- Measure: `rewind.exe --bench SECONDS old|new` runs a two-monitor load without a screen.
- Clips: `Videos\Rewind\<game>`. Log with a stats line every 10 s: `%LOCALAPPDATA%\Rewind\log.txt`.

## Licence

MIT (see `LICENSE`). `native/nvEncodeAPI.h` is NVIDIA's header, under the MIT-style notice at the top of that file.
Rewind is an independent project, not affiliated with or endorsed by NVIDIA.
