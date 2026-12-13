# ytss — YouTube Stream 'n' Save Sound

A Windows CLI that pulls audio from YouTube URLs, **plays it through your default
audio device, and records the exact same audio to WAV at the same time** — plus
driverless loopback capture so you can record anything playing on the machine
while listening through your speakers.

The "virtual sound device" idea is implemented without kernel drivers:
`record --loopback` and `monitor` tap a WASAPI render endpoint's mix directly,
and `monitor` re-renders the tapped audio to your output device while recording
it — watch through it, record through it, no virtual-audio-cable driver needed.

## Features

- `watch` — download (or `--stream`) a URL, play it live, record a simultaneous WAV
- `download` — save best audio, optionally transcoded (`--format mp3|m4a|opus|wav`)
- `play` — play local audio/video files to any output device
- `record` — record an input device (mic/line), or tap any playback device's mix
- `monitor` — capture a source, re-render it to speakers, and record at the same time
- `devices` — list audio endpoints (`*` marks defaults)
- Browser cookies for age-restricted / login-required content
- Crash-resilient WAVs: the header is re-patched every 1 MiB written, so even a
  hard-killed recording stays playable
- Graceful Ctrl-C: first press finalizes the file, second press force-exits

## Requirements

| Component | Notes |
|---|---|
| Windows 10/11 | WASAPI via cpal; loopback via COM |
| Rust toolchain | edition 2024 (1.85+); built with rustc 1.99 |
| yt-dlp | on PATH, pip `--user` install, or `python -m yt_dlp` |
| ffmpeg | on PATH (`winget install Gyan.FFmpeg`) |
| Node.js or Deno (recommended) | current YouTube requires a JS runtime to solve signature challenges; ytss auto-detects one and passes the needed yt-dlp flags |
| A logged-in browser (optional) | for `--cookies-from-browser` on age-restricted content |

Tested on Windows 11 with ffmpeg 8.x, pip-installed yt-dlp, and Node.js.

## Build

```powershell
cargo build --release
# binary: target\release\ytss.exe
```

## Quick start

```powershell
ytss devices        # see what's available
ytss watch "https://youtu.be/n_ykkvjyqpU" --cookies-from-browser firefox
# plays to the default device, records "<title>.wav", Ctrl-C to stop early
```

## Commands

### `ytss watch <URL>` — play + record (the main one)

| Flag | Meaning |
|---|---|
| `-o, --output <path>` | recording path; default `<title>.wav` (`.wav` appended if missing) |
| `--device <name>` | output device, case-insensitive substring; default: system default |
| `--stream` | pipe yt-dlp's stdout straight into ffmpeg — no temp file, and playback starts without waiting for the full download |
| `--keep` | keep the temp download after the run |
| `--duration <secs>` | stop after N seconds |
| `--cookies-from-browser <browser>` | `chrome`, `firefox`, `edge`, `brave` — for age-restricted / login-required content |

Default mode downloads best audio to `%TEMP%\ytss-<pid>-<timestamp>\` first
(deleted afterwards unless `--keep`). Examples:

```powershell
ytss watch "https://www.youtube.com/watch?v=n_ykkvjyqpU" --cookies-from-browser firefox
ytss watch <URL> --duration 8 -o test.wav          # short capture
ytss watch <URL> --stream                          # no temp file, starts sooner
```

### `ytss download <URL>`

```powershell
ytss download <URL>                                # "<title> [<id>].<ext>" in cwd
ytss download <URL> --format mp3 -o song.mp3       # extract/transcode via ffmpeg
ytss download <URL> --cookies-from-browser chrome
```

### `ytss play <files...>`

Decodes each file through ffmpeg to the output device's native format and plays
them in order; Ctrl-C stops the queue.

```powershell
ytss play song.wav other.flac --device "JBL"
```

### `ytss record`

Records an input device, or taps a playback device's mix with `--loopback`
(optional value = device substring; bare `--loopback` taps the default render
device). The WAV is written in the source's own channel count / sample rate.

```powershell
ytss record                                       # default input mic
ytss record --loopback --duration 30              # tap whatever is playing
ytss record --loopback "Speakers" -o mix.wav      # tap a named device
```

### `ytss monitor`

The "virtual sound device" experience: capture a source (input device or
loopback tap), re-render it to an output device **and** record it simultaneously.

```powershell
ytss monitor --loopback --to "Headphones"         # hear + record system playback
ytss monitor --from "Line In" --to "JBL Quantum"  # mic through speakers, recorded
```

> Feedback warning: tapping a render device and re-rendering to the *same*
> device creates an audio feedback loop. Point `--to` at a different device.

### `ytss devices`

Lists output and input devices; `*` marks the system defaults. Device
selection everywhere accepts a case-insensitive substring; ambiguous matches
are rejected with the candidate list printed.

## Output details

- WAV format: 16-bit PCM, little-endian. The header reserves a `ds64` slot
  (as `JUNK`) from the start; once data passes 4 GiB the file is promoted in
  place to **RF64** (EBU Tech 3306), so recordings of any length stay valid —
  small files remain ordinary RIFF WAVs readable everywhere
- `watch` records at the **output device's** sample rate and channel layout —
  a 7.1-capable device (e.g. a gaming headset in surround mode) yields an
  8-channel WAV; ordinary players downmix to stereo on playback
- `record` / `monitor` record at the **source's** format (mix format or input config)
- Default names: `watch` → sanitized `<title>.wav` (title lookup is capped at
  30 s; on failure `ytss-<UTC timestamp>.wav`), `record` → `record-<ts>.wav`,
  `monitor` → `monitor-<ts>.wav`

## Robustness

- **Ctrl-C** (first press): threads wind down, the WAV header is finalized with
  the true length. Second press: immediate exit.
- **Hard kill / crash**: the WAV header is re-patched every 1 MiB of audio
  written, so the file on disk stays playable — truncated by at most ~1 MiB.
  (A regression test simulates the kill: `cargo test`.)
- ffmpeg is killed and reaped *before* the decode pipe is torn down, so stopping
  never logs spurious "Error muxing a packet" messages.

## Troubleshooting

| Symptom | Fix |
|---|---|
| `Sign in to confirm your age` | re-run with `--cookies-from-browser firefox` (or chrome/edge/brave) using a logged-in YouTube session |
| `No supported JavaScript runtime could be found` / missing formats | install Node.js (`winget install OpenJS.NodeJS.LTS`) — ytss then passes `--js-runtimes` + `--remote-components ejs:github` automatically |
| `ffmpeg not found on PATH` | `winget install Gyan.FFmpeg` |
| `yt-dlp not found` | `pip install yt-dlp` |
| `RequestsDependencyWarning` from Python | harmless version warning from yt-dlp's Python environment |
| Squealing during `monitor` | tap and re-render target are the same device — choose a different `--to` |

## Helper script

`test.ps1` records one specific video end-to-end (plays + saves). It refuses to
start if another `ytss` instance is running:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File test.ps1
```

## Architecture

See [ARCHITECTURE.md](ARCHITECTURE.md) for the pipeline, threading model,
WASAPI loopback details, and the failure modes this design defends against.
