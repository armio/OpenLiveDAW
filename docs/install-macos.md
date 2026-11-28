# Installing OpenLiveDAW on a Mac

OpenLiveDAW is in early development. Builds are made automatically for Apple
Silicon Macs (M1 and later) running macOS 12 or newer. They are not notarised by
Apple yet, so the first launch needs one extra step.

## 1. Download

1. Sign in to GitHub and open the project's
   [Actions page](https://github.com/armio/OpenLiveDAW/actions/workflows/ci.yml).
2. Open the most recent run with a green tick.
3. At the bottom of the run page, under **Artifacts**, download
   **OpenLiveDAW-macOS**.
4. Unzip the download and open the `.dmg` inside.
5. Drag **OpenLiveDAW** onto **Applications**.

## 2. First launch

macOS blocks apps that Apple has not notarised.

1. Open OpenLiveDAW from Applications. macOS says it could not verify the app.
   Click **Done**.
2. Open **System Settings > Privacy & Security**, scroll down to **Security**, and
   click **Open Anyway** next to the OpenLiveDAW message. Confirm with your
   password or Touch ID.

If you prefer the Terminal, this does the same:

```sh
xattr -dr com.apple.quarantine /Applications/OpenLiveDAW.app
```

## 3. Permissions

macOS asks twice. Both are needed.

| Prompt | Why | If you said no |
| --- | --- | --- |
| **Microphone** | macOS guards every audio input this way, including Dante Virtual Soundcard and the console's USB connection. Without it the app receives silence. | System Settings > Privacy & Security > Microphone, switch OpenLiveDAW on, restart the app. |
| **Local Network** | Lets the app talk to the mixing console for track names, colours and scene recalls. | System Settings > Privacy & Security > Local Network, switch OpenLiveDAW on. |

## 4. Try it without any hardware

Start the app in demo mode to explore the interface with a simulated 48-track
show. Nothing is recorded in demo mode.

```sh
/Applications/OpenLiveDAW.app/Contents/MacOS/openlivedaw --demo
```

## 5. Before a real recording

- Audio device: Dante Virtual Soundcard, or the console's USB connection.
- Sample rate: the same as the console. OpenLiveDAW never resamples and will not
  change the rate of a network audio device for you.
- Recording folder: a fast internal or external SSD formatted as APFS.
- Keep the Mac on mains power and close other audio applications.

## Building from source

```sh
xcode-select --install                 # Apple's command line tools
curl https://sh.rustup.rs -sSf | sh    # Rust
git clone https://github.com/armio/OpenLiveDAW && cd OpenLiveDAW
cargo run --release -p oldaw-app -- --demo
scripts/bundle-macos.sh                # optional: makes dist/OpenLiveDAW.app and a .dmg
```

## Reporting a problem

Please include the macOS version, the Mac model, the audio device and its channel
count and sample rate, what you did, and what happened. For recording problems,
attach the session's `.oldaw` and `.oldaw.journal` files (not the audio).
