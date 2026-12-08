# OpenLiveDAW

An open-source, lightweight multitrack recorder and virtual-soundcheck player for
live sound, written in Rust with [GPUI](https://www.gpui.rs): arm everything, press
one button, never lose the show, and play it back to the console the next afternoon.

![OpenLiveDAW Tracks view: 48 tracks with waveforms, markers and the transport bar](docs/images/tracks-view.png)

<details>
<summary>Meters view</summary>

![OpenLiveDAW Meters view: a 48-channel meter bridge with peak, RMS, peak hold and clip indicators](docs/images/meters-view.png)

</details>

*Screenshots from the built-in demo show (`openlivedaw --demo`).*

> **Status: early development.** See [Status](#status) for what is built and tested
> today and what is still on the plan. Do not rely on it for a paid gig yet.

Primary platform: **macOS** (Apple Silicon, CoreAudio). Linux is used for
development and CI; Windows is planned.

## Design goals

1. **Never lose a recording.** Power loss, a crash, a full or slow disk, a Dante
   cable pulled mid-song: every one of these must leave playable files.
2. **One job, done well.** Record and play back many mono tracks. No plug-ins, no
   mixing, no editing. Edit in the DAW of your choice afterwards (AAF / Reaper
   export).
3. **Made for audio-over-IP.** 48–128 channels through a Dante/AES67/AVB sound
   device, bit-transparent 24-bit, no resampling, the network clock is never
   second-guessed.
4. **Touch first.** Usable on a touchscreen at front-of-house in the dark: large
   targets, no hover, no right-click, no modifier keys, nothing destructive on a
   single tap.
5. **The console is the source of truth.** Track names, colors and scene recalls
   come from the desk (Yamaha DM series first).

## How it protects your audio

| Risk | What OpenLiveDAW does |
| --- | --- |
| Power cut / crash while recording | Every file's header is rewritten in place every few seconds, so files are valid WAVs up to the last checkpoint. On the next launch the header is rebuilt from the file length, so audio written after the checkpoint is recovered too. |
| Session file corruption | Every change (take started, marker added, track renamed) is appended to an fsynced journal before it takes effect; snapshots are replaced atomically and the previous one is kept. |
| Disk too slow | The audio thread only copies into a lock-free ring buffer. A separate writer thread drains it, and fsync runs on a third thread so a slow flush cannot back up the audio. |
| Buffer overflow anyway | The dropped span is replaced by silence of exactly the same length (tracks stay aligned), logged in the take and marked on the timeline. |
| Disk filling up | Remaining time is shown continuously; the take is closed cleanly before the disk is full. |
| Files larger than 4 GB | Files start as plain WAV and are converted to RF64 in place only when needed. |
| Audio device disappears | The take is closed, the device is re-opened as soon as it returns and recording resumes in a new take. |
| Pressing Stop by accident | Stop asks for confirmation while recording; Record Lock disables it altogether. |
| Forgetting to press Record in time | A pre-record buffer keeps the last seconds in memory. |
| Overwriting a take | Audio files are created exclusively; an existing file is never replaced. |

## Feature plan

Legend: **done** = implemented with automated tests · **wip** = being built ·
**next** = planned for the first releases · **later** = on the roadmap.

### Recording

| Feature | State |
| --- | --- |
| One-button record of all armed tracks, one mono Broadcast WAV per track | wip |
| 24-bit (bit-transparent for 24-bit network audio) and 32-bit float, 44.1–192 kHz | done (file layer) |
| RF64 beyond 4 GB, `bext` time stamp ("spot to original time stamp"), iXML track names | done |
| Crash-safe files and header recovery | done |
| Crash-safe session (journal + atomic snapshots) | done |
| Pre-record buffer | wip |
| Record Lock and stop confirmation | wip |
| Take-based linear timeline, sequential or time-of-day | done (model) |
| Mirror recording to a second drive, isolated from the first | next |
| Keep the Mac awake (no sleep, no App Nap), battery and thermal warnings | next |
| Scheduled and signal-triggered record | later |

### Monitoring

| Feature | State |
| --- | --- |
| Meter bridge for 48–128 channels: peak, RMS, peak hold, latched clip | wip |
| Disk time remaining, buffer fill, dropout counter, device and console state always visible | wip |
| "Armed but silent" warning (a dead line or wrong patch is caught during line check) | next |
| Meter bridge in a second window for another display | next |
| Health log and end-of-show report (takes, dropouts, markers) | next |

### Markers and navigation

| Feature | State |
| --- | --- |
| One-tap markers while recording or playing, rename later, previous/next | wip |
| Automatic markers when the console recalls a scene | wip |
| Set-list import: paste the set list, markers get the song names in order | next |
| Songs as regions; loop a song for soundcheck | wip (loop) |
| Markers from Stream Deck / MIDI / OSC / console user-defined keys | next |

### Virtual soundcheck

| Feature | State |
| --- | --- |
| Disk-streamed playback, each track to its own output, sample-aligned | wip |
| Locate, loop, mute, solo | wip |
| Audio leaves the outputs only in Play (no accidental monitoring into the PA) | wip |
| "Playback to console" guard banner before the first Play of a session | next |

### Console integration

| Feature | State |
| --- | --- |
| Yamaha DM5 / DM5 Compact, DM7, DM3: track names and colors follow the console | wip |
| Scene recall notifications | wip |
| Mock console for development without hardware | wip |
| Find the console on the network automatically | done |
| Transport from console user-defined keys | later |
| Other consoles (Behringer/Midas, Allen & Heath, DiGiCo) | later |

### Audio over IP

| Feature | State |
| --- | --- |
| Any CoreAudio device: Dante Virtual Soundcard, console USB, Dante PCIe/Thunderbolt, AVB | wip |
| Never resamples; refuses to change an AoIP device's sample rate behind your back | wip |
| Pre-flight check: disk speed, free time, sample-rate match, channel counts, open-file limit | wip |
| Native AES67 receive without a virtual soundcard (SAP discovery, RTP by time stamp) | later |

### Export

| Feature | State |
| --- | --- |
| AAF with linked Broadcast WAVs (Pro Tools, Nuendo, Logic, Resolve, Ardour) | wip |
| Reaper project, markers as CSV | done |
| Per-song export of consolidated multitracks | next |
| Stereo reference bounce for the band | later |

### Further ahead

- Engine in its own process, so that recording continues if the user interface dies.
- Backup-recorder mode: a second machine follows the main one over the network.
- Checksum-verified offload to backup drives.
- LTC/MTC time stamps.
- OSC/MIDI remote and a phone-sized web remote with a big REC state.

### Not planned

Plug-ins, mixing, audio editing, MIDI tracks, comping. Export and use a full DAW.

## Repository layout

| Crate | Purpose |
| --- | --- |
| `oldaw-core` | Session model, event journal, timecode, lock-free meters, engine contract |
| `oldaw-bwf` | Crash-safe Broadcast WAV / RF64 writer, tolerant reader, recovery |
| `oldaw-engine` | Device backends, real-time capture, disk writer, playback |
| `oldaw-aaf` | Pure-Rust AAF writer |
| `oldaw-console` | Console metadata link (Yamaha DM series) and mock console |
| `oldaw-app` | The GPUI application (`openlivedaw`) |
| `oldaw-cli` | Headless recorder and tools (`oldaw`) |

The touch-interface rules were derived with the UI/UX Pro Max skill vendored under
`.claude/skills/ui-ux-pro-max`.

## Building

```sh
# macOS: Xcode command line tools and a recent stable Rust
cargo run --release -p oldaw-app

# Linux (Ubuntu 24.04)
sudo apt-get install libasound2-dev libxkbcommon-dev libxkbcommon-x11-dev \
     libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev libxcb1-dev
cargo run --release -p oldaw-app

cargo test --workspace
```

## Status

| Crate | State |
| --- | --- |
| `oldaw-core` | Implemented, 61 tests |
| `oldaw-bwf` | Implemented, 35 tests (simulated crashes, RF64, cross-check with Python's `wave`) |
| `oldaw-engine` | Recording, waveform peak files, playback with locate/loop/mute/solo, device-loss recovery, export. Tested on a simulated device; recording confirmed on a Mac through a CoreAudio loopback device. |
| `oldaw-aaf` | Implemented; every written file is read back with the `aaf2` library in tests. Not yet opened in a DAW. |
| `oldaw-export` | AAF, Reaper project and markers CSV, reachable from the Session view. No DAW has imported an export yet. |
| `oldaw-app` | Meters, combined Tracks view with waveforms, Session and Setup, wired to the engine |
| `oldaw-cli` | Headless devices / record / play / recover / info |
| `oldaw-console` | Yamaha RCP link, mock console and network discovery. Finding and connecting to a DM5 Compact confirmed on real hardware; name, color and scene sync not yet confirmed on a real console. |

Download the Mac app from the [Releases page](https://github.com/armio/OpenLiveDAW/releases); see [docs/install-macos.md](docs/install-macos.md) for the first launch.

## License

GPL-3.0-or-later.

The app bundles the [Inter](https://rsms.me/inter) typeface (SIL Open Font License 1.1,
`crates/oldaw-app/assets/fonts/OFL.txt`), cut for the app by `scripts/build-fonts.py`.

## Releasing

Bump `version` in `[workspace.package]` of `Cargo.toml`, merge to `main`, then tag
that commit with the same version:

```sh
git tag v0.1.0 && git push origin v0.1.0
```

The Release workflow tests the workspace, builds the Mac app and publishes a
pre-release with the `.dmg` and `.zip` attached.
