# ytss Architecture

How `ytss` moves audio from a YouTube URL (or any playback device) to speakers
and to a WAV file on the same machine — and the failure modes the design
defends against.

## Design goals

1. **Record exactly what you hear.** In `watch`, the WAV is written from the
   same sample stream that feeds the speakers — sample-identical, no separate
   loopback capture that could drift or miss packets.
2. **No kernel drivers.** The "virtual sound device" use case is served by
   WASAPI shared-mode *loopback* (tapping a render endpoint's mix) plus a
   re-render path (`monitor`), instead of a virtual-audio-cable driver.
3. **Bounded memory, realtime pacing.** Decoding runs ahead only as far as a
   ~2-second pump allows; backpressure paces ffmpeg to realtime.
4. **Files survive accidents.** Graceful Ctrl-C finalizes the WAV; even a hard
   kill leaves a playable file (periodic header patching).

## Pipelines

### `watch` (download / stream → play + record)

```mermaid
flowchart LR
    URL["YouTube URL"] --> YT["yt-dlp"]
    YT -- "default: bestaudio to temp dir" --> DF["ffmpeg decode"]
    YT -- "--stream: stdout pipe" --> SF["ffmpeg decode"]
    DF -- "raw f32le on stdout" --> RD["reader thread"]
    SF -- "raw f32le on stdout" --> RD
    RD -- "mpsc Vec of f32" --> SK["wav-sink thread"]
    RD -- "blocking push (realtime pacing)" --> PM["Pump (bounded ring)"]
    SK -- "f32 to i16" --> WAV[("title .wav")]
    PM -- "drain in callback" --> OUT["cpal WASAPI output stream"]
    OUT --> DEV["output device (speakers)"]
```

### `monitor` / `record --loopback` (driverless tap)

```mermaid
flowchart LR
    SRC["source: input device OR WASAPI loopback tap of a render endpoint"] -->|f32 chunks| PM["Pump"]
    SRC -- "mpsc" --> SK["wav-sink thread"]
    SK --> WAV[("monitor TIMESTAMP .wav")]
    PM -- "drain in callback" --> OUT["cpal WASAPI output stream"]
    OUT --> DEV["--to device (speakers)"]
```

(`record --loopback` is the same minus the pump/output: tap → WAV only.)

## Module map

| Module | Role |
|---|---|
| `main.rs` | clap CLI, six subcommands, Ctrl-C handler (`STOP` atomic), shutdown orchestration |
| `ytdlp.rs` | locates yt-dlp (PATH → pip `--user` Scripts → `python -m yt_dlp`), cookie + JS-runtime flags, `download_cmd` / `stream_cmd` / `title()` |
| `decode.rs` | spawns ffmpeg to decode any input to raw **f32le on stdout** at the device's rate/channel count |
| `stream.rs` | the `watch`/`play` engine: reader thread, main loop, teardown ordering |
| `pump.rs` | backpressured f32 ring buffer pacing producers to realtime |
| `output.rs` | cpal output stream draining the pump into the device's native sample format |
| `capture.rs` | cpal input capture (F32/I16) → f32 chunks to channel + optional pump |
| `loopback.rs` | WASAPI shared-mode loopback tap via COM (STA thread), mix-format parsing, conversion to f32 |
| `sink.rs` | wav-sink thread: mpsc → i16 conversion → `WavWriter`, finalizes on channel close |
| `wavio.rs` | PCM WAV writer: periodic header patching, in-place RF64 promotion past 4 GiB, Drop finalization |
| `devutil.rs` | device discovery, substring matching, endpoint-id extraction |
| `util.rs` | PATH lookup, Windows filename sanitizing, UTC timestamps |

## The audio path in detail

### Source acquisition (`ytdlp.rs`)

- **Resolution order:** `yt-dlp` on PATH → pip `--user` Scripts dir
  (`%APPDATA%\Python\PythonXY\Scripts\yt-dlp.exe`, newest PythonXY) →
  `python` / `py` / `python3` with `-m yt_dlp` (probed via `--version`).
- **JS challenges:** current YouTube requires solving signature/"n" challenges
  with a downloaded solver script. ytss probes for `node` then `deno` on PATH
  and, when found, adds `--js-runtimes <rt> --remote-components ejs:github` to
  *every* invocation. Without this, extraction fails or yields missing formats.
- **Cookies:** `--cookies-from-browser <value>` is appended when requested —
  the only way through age gates ("Sign in to confirm your age").
- **Title:** `title()` runs `--print title --no-playlist` with a **30 s cap**
  (polling `try_wait`, killing on timeout). The `after_move:title` variant used
  to stall indefinitely and hung `watch`; the cap plus timestamp fallback name
  (`ytss-<UTCts>.wav`) make title lookup strictly best-effort.

### Decode (`decode.rs`)

ffmpeg is the universal decoder:

```
ffmpeg -hide_banner -loglevel error -i <file|pipe:0> \
       -f f32le -acodec pcm_f32le -ar <device_rate> -ac <device_channels> -vn pipe:1
```

- Output is raw little-endian f32 on stdout — no container, no resampling
  surprises downstream.
- `-ar`/`-ac` come from the *output device's* `default_output_config()`, so
  playback and recording happen in the device's native layout (this is why a
  7.1 headset yields an 8-channel WAV).
- `stream_cmd` (`-o -`) pipes yt-dlp's stdout directly into ffmpeg for
  `--stream` mode; `spawn_decode_file` handles the temp-file mode.

### Reader thread (`stream.rs`)

Reads 16 KiB from ffmpeg's stdout, decodes `chunks_exact(4)` → `f32`, then:

1. `tx.send(samples.clone())` — to the wav-sink (recording), and
2. `pump.push(&samples)` — **blocking**, which is the realtime pacing: ffmpeg
   can run at most one pump-capacity ahead of the speakers.

Exits on `STOP`, EOF, or read error (`Interrupted` is retried); sets the `eof`
atomic; dropping `tx` finalizes the WAV. The main loop polls every 50 ms and
exits on `STOP`, `--duration` expiry, or `eof && pump.is_empty()` (plus a
120 ms wait so the device's own buffer drains).

### Pump (`pump.rs`)

`Mutex<VecDeque<f32>>` with a capacity in **samples** (192,000 ≈ 2 s of stereo
48 kHz; ≈ 0.5 s on an 8-channel device):

- `push` — producers: blocks (5 ms polling) until the chunk fits or stop is
  requested; returns `false` on stop.
- `try_push` — realtime callbacks (capture/loopback): never blocks, drops
  overflow rather than stalling the audio thread.
- `drain_into_f32/i16/u16/i32` — output callbacks: pop without blocking;
  underruns are filled with silence (`0.0`, or `32768` for u16). Format
  conversion happens here, so the cpal callback matches the device's native
  sample format exactly.
- Mutex poisoning is tolerated (`unwrap_or_else(|e| e.into_inner())`).

### Output (`output.rs`)

cpal `build_output_stream` specialized per `SampleFormat` (F32/I16/U16/I32);
the callback only drains the pump. The returned `Stream` must be kept alive —
dropping it stops playback (used as the shutdown lever).

### Recording (`sink.rs` + `wavio.rs`)

The sink thread converts f32 → i16 (`clamp(-1,1) * 32767`, rounded) and writes
through `WavWriter`:

- 80-byte header: `RIFF` + `JUNK`(28) reserving the exact `ds64` footprint at
  offset 12 + `fmt ` + `data`; format tag 1, little-endian.
- **Periodic header patching:** every `PATCH_INTERVAL` (1 MiB) of data written,
  the header is re-written in place with the true current length and the cursor
  repositioned to the append point. A `TerminateProcess` kill never runs Drop —
  patching means the file on disk is always valid, stale by at most 1 MiB.
- `finish()` / `Drop` write the final exact header.
- **RF64 promotion:** once `data_bytes > u32::MAX − 72` (the 32-bit RIFF size
  field would overflow), the next header patch rewrites bytes 0..48 in place —
  `RIFF`→`RF64`, `JUNK`→`ds64` with 64-bit riffSize/dataSize/sampleCount —
  and the `data` size field becomes `0xFFFFFFFF`. Audio never moves; the same
  reservation trick FFmpeg's wav muxer uses in `rf64=auto` mode (EBU Tech 3306).

## WASAPI loopback — the driverless "virtual device" (`loopback.rs`)

Runs on one **STA thread** (COM apartment, `CoInitializeEx(APARTMENTTHREADED)`):

1. `MMDeviceEnumerator` → `GetDevice(endpoint_id)` (cpal device id) or
   `GetDefaultAudioEndpoint(eRender, eMultimedia)`.
2. `Activate(IAudioClient)` → `GetMixFormat` → `Initialize(SHAREMODE_SHARED,
   AUDCLNT_STREAMFLAGS_LOOPBACK, mix_format)` → `Start`.
3. Capture loop: `GetCurrentPadding` (5 ms poll when empty) → `GetBuffer` →
   convert → `tx.send` + optional `pump.try_push` → `ReleaseBuffer`.
   `AUDCLNT_BUFFERFLAGS_SILENT` packets become zero-filled chunks.
4. The mix format (channels/rate) is reported once over `fmt_tx` so the caller
   opens the WAV in the tapped mix's own format.

Mix-format parsing handles `WAVEFORMATEXTENSIBLE` (0xFFFE) with IEEE-float
subformat (GUID data1 = 3) or PCM at 16/24/32 bits; conversion divides by
2^(bits-1) into f32 [-1, 1].

This is what replaces a virtual audio cable: any app's playback becomes
recordable (and, via `monitor`, re-renderable to another device) without a
driver. `record`/`monitor` treat the tap as just another f32 source.

## Concurrency model

| Thread | Role | Blocking rules |
|---|---|---|
| main | poll STOP/duration/eof; orchestrate teardown | sleeps 50–120 ms between polls |
| `ffmpeg-reader` | pipe → f32 → sink + pump | `pump.push` may block (that's the pacing) |
| `wav-sink` | mpsc → i16 → file writes | file I/O only |
| cpal callbacks | pump ↔ device (realtime) | **never block** — drain/try_push only |
| loopback STA | WASAPI mix → f32 | 5 ms padding poll |
| child processes | yt-dlp, ffmpeg | OS-scheduled; stderr inherited |

Synchronization: `std::sync::mpsc` for sample chunks (unbounded; the producer
is paced upstream by the pump), `Mutex<VecDeque>` inside the pump, and three
atomics — `STOP` (global graceful-stop), `eof` (reader → main), `Pump.stop`
(teardown wake).

### Shutdown ordering (`stream.rs`) — and why it looks strange

```
ffmpeg.kill(); ffmpeg.wait();   // 1. decoder dies FIRST
pump.request_stop();            // 2. wake a producer blocked in push
drop(out_stream);               // 3. stop playback
reader.join();                  // 4. reader exits (EOF or stop)
sink.join();                    // 5. WAV finalized with true length
```

Killing ffmpeg before anything tears down the PCM pipe is deliberate: if the
reader drops the pipe's read end while ffmpeg is still writing, ffmpeg logs
`Error muxing a packet: Invalid argument` on every stop. With the decoder dead
first, no write can ever target a closed pipe. (This was a real observed race,
fixed by reordering; the 45-minute verification run stopped cleanly with zero
decoder errors.)

### Ctrl-C (`main.rs`)

`SetConsoleCtrlHandler` catches CTRL_C/BREAK/CLOSE. First press sets `STOP`
and reports "handled" — workers wind down and the WAV is finalized. A second
press falls through to the default (terminate). Every long loop checks `STOP`.

## Command implementations

- **`watch` (default):** title lookup → download `bestaudio/best` to
  `%TEMP%\ytss-<pid>-<UTCts>\source.<ext>` → `spawn_decode_file` →
  `stream::run` (play + record) → temp dir removed unless `--keep` (also on
  failure paths) → prints `Recorded N bytes to <path>`.
- **`watch --stream`:** `stream_cmd` stdout piped into `spawn_decode_pipe`;
  yt-dlp is killed after the run. No temp file; playback need not wait for a
  full download.
- **`record`:** loopback tap or cpal input → mpsc → sink. WAV uses the
  source-reported format (`LoopbackFmt` or input config).
- **`monitor`:** same sources, but chunks also `try_push` a pump that feeds an
  output stream (`--to`). Teardown: stop source → drop output → pump stop →
  join sink.
- **`play`:** per file, `spawn_decode_file` → `stream::run` with no recorder;
  `STOP` breaks the queue between files.
- **`devices`:** prints endpoints; defaults are marked by comparing resolved
  endpoint-id *strings* (cpal device handles never compare equal).

## Failure handling and hard-won fixes

| Problem | Fix |
|---|---|
| ffmpeg `Error muxing a packet` on every stop | teardown race — decoder is killed + reaped before the pipe read end is dropped (see ordering above) |
| `watch` hung forever resolving the title | `--print title` (the `after_move:` variant can stall) with a 30 s cap + timestamp fallback filename |
| YouTube signature/"n" challenges unsolved | auto-detect node/deno; pass `--js-runtimes` + `--remote-components ejs:github` |
| Age-restricted videos | `--cookies-from-browser` passthrough |
| WAV unplayable after a hard kill | header re-patched every 1 MiB; Drop finalization otherwise; regression test `wavio::tests::hard_kill_leaves_valid_header` simulates the kill via `mem::forget` |
| Realtime audio thread stalls | callbacks only `try_push`/drain; blocking lives in the reader thread |

## Limitations

- **RF64 interop** — past 4 GiB, recordings become RF64 (`ds64` 64-bit sizes).
  FFmpeg/VLC/Audacity/modern Windows read them; only pre-RF64 (~pre-2007) tools
  that demand the 32-bit RIFF header will not. Small files stay plain RIFF
  with a universally-skipped `JUNK` filler.
- **`monitor` feedback loop** when the tapped render device and `--to` are the
  same device — inherent to re-rendering a tap; use a different output.
- **cpal input capture supports F32/I16 only** (`capture.rs`); the loopback
  path handles 16/24/32-bit PCM and float from the WASAPI mix.
- **Pump capacity is in samples**, so headroom shrinks with channel count
  (~2 s stereo, ~0.5 s at 8 ch).
- `watch`'s default mode waits for the full audio download before playback
  starts (`--stream` avoids this).
- Recordings are 16-bit PCM — quiet 24-bit sources lose a bit of dynamic range
  in the WAV (playback itself uses the device's native format).

## Testing

- `cargo test` — `wavio::tests::hard_kill_leaves_valid_header` (write past one
  patch interval, leak the writer, assert the on-disk header stays RIFF-valid),
  `promotion_threshold` (boundary at `u32::MAX − 72`),
  `rf64_header_matches_reference` (byte-exact vs the EBU Tech 3306 worked
  example: 5 GB of stereo audio) and `promoted_writer_emits_rf64` (a full
  promoted file, self-consistent; also ffprobe-checked during development).
- End-to-end verification recipe used during development: run `watch`, then
  check `ffprobe` (codec/duration/channels), a full `ffmpeg -f null -` decode
  pass (zero errors), `volumedetect` (non-silent content), and the growth rate
  (bytes/s must equal `sample_rate × channels × 2`).
