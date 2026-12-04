# oldaw - headless OpenLiveDAW

A small command line on top of `oldaw-engine`: the same recorder and player as the
application, without a window. Useful on a backup machine, over SSH, and for testing.

```
oldaw devices
oldaw record --dir DIR --name NAME [--device NAME] [--backend NAME] [--rate HZ]
             [--tracks N] [--bits 16|24|32f] [--seconds N] [--pre-record N]
oldaw play SESSION_FILE [--device NAME] [--backend NAME] [--from SECONDS]
oldaw recover PATH...
oldaw info SESSION_FILE
```

| Command   | What it does |
|-----------|--------------|
| `devices` | Lists the devices of every backend with channel counts and sample rates. |
| `record`  | Creates the session `DIR/NAME.oldaw` with `--tracks` armed tracks (default 64), opens the device and records until `--seconds` have passed or Ctrl-C. Prints one status line per second (elapsed, loudest input peak, disk time left, dropouts) and every alert. |
| `play`    | Opens a session and plays it through the device outputs from `--from` seconds (default 0) to the end, or until Ctrl-C. |
| `recover` | For a `.wav` file: repairs the header after a crash (`oldaw_bwf::recover`). For a `.oldaw` session file: opens the session, which repairs every interrupted take, and prints what was found. |
| `info`    | Prints tracks, takes (number, start, length, status, dropouts) and markers. Read-only: it never modifies the session. |

Notes

- Ctrl-C (and SIGTERM on Unix) stops the transport and shuts the engine down in
  order, so files are finalized and the session is saved. Do not press it twice
  in a hurry: the second one is ignored, the shutdown still completes.
- `--backend sim` selects the built-in simulated device (`Sim 64`, `Sim 128`), which
  needs no hardware. Without `--backend`/`--device` the default device of the first
  real backend is used, or the simulated device when there is none.
- Without `--rate`, `record` follows the rate the device is running at (48000 Hz
  if the device does not say). The engine refuses to change the rate of a device
  that is clocked by the network.
- `--pre-record N` keeps N seconds of audio in memory before recording starts
  (default 0 for the CLI, because recording starts immediately).
- If the audio device disappears while recording, the take is finalized, the engine
  retries the device every 2 s and starts a new take by itself when it is back.
- Exit status: 0 on success, 1 when the command failed, 2 for a usage error.
