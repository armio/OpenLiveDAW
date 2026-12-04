# Installing OpenLiveDAW on a Mac

OpenLiveDAW runs on Apple Silicon Macs (M1 and later) with macOS 12 or newer.
It is an early preview and is not yet notarized by Apple, so the first launch
needs one extra step in System Settings. Everything below takes about five minutes.

## 1. Download and install

1. Open the [Releases page](https://github.com/armio/OpenLiveDAW/releases).
2. Under the newest release, click **OpenLiveDAW-…-macos-arm64.dmg** to download it.
3. Double-click the downloaded `.dmg`. A window opens with the OpenLiveDAW icon and
   an Applications folder.
4. Drag **OpenLiveDAW** onto **Applications**.
5. Eject the disk image (drag it to the Trash in the Dock, or click the eject
   button next to it in Finder).

Want the very latest changes instead? Signed-in GitHub users can download the
**OpenLiveDAW-macOS** artifact from the most recent green run on the
[Actions page](https://github.com/armio/OpenLiveDAW/actions/workflows/ci.yml).
These builds are newer but less tested, and expire after 30 days.

## 2. First launch: allow the app in System Settings

Because the app is not notarized, macOS stops it the first time.

1. Open **Finder → Applications** and double-click **OpenLiveDAW**.
2. macOS shows **"OpenLiveDAW" Not Opened** (on older macOS: "cannot be opened
   because Apple cannot check it for malicious software"). Click **Done**.
   Do not click Move to Trash.
3. Open **System Settings** (Apple menu → System Settings).
4. In the sidebar, click **Privacy & Security**.
5. Scroll down to the **Security** section. You will see
   *"OpenLiveDAW" was blocked to protect your Mac.* Click **Open Anyway**.
   This button only appears for about an hour after step 1; if it is missing,
   repeat step 1.
6. Confirm with your password or Touch ID.
7. A last dialog asks whether to open it. Click **Open Anyway**.

macOS remembers this: from now on OpenLiveDAW opens normally.

Alternative for Terminal users (does the same as steps 1–7):

```sh
xattr -dr com.apple.quarantine /Applications/OpenLiveDAW.app
```

## 3. Permissions macOS asks for

OpenLiveDAW needs two permissions. macOS asks for each the first time it is used.
Click **Allow** both times.

| Prompt | When it appears | Why it is needed |
| --- | --- | --- |
| **"OpenLiveDAW" would like to access the microphone** | The first time you open an audio device in Setup | macOS treats every audio input as a microphone, including Dante Virtual Soundcard and the console's USB audio. Without it you record silence. |
| **"OpenLiveDAW" would like to find and connect to devices on your local network** | The first time you search for or connect to a console | Needed to talk to the mixing console for track names, colors and scene markers. |

If you clicked **Don't Allow** by mistake:

- **Microphone:** System Settings → **Privacy & Security** → **Microphone** →
  switch **OpenLiveDAW** on. Quit and reopen OpenLiveDAW.
- **Local Network:** System Settings → **Privacy & Security** → **Local Network** →
  switch **OpenLiveDAW** on.

## 4. Connect the Mac to the console's network

Skip this if you only record through the console's USB connection and do not want
track names from the console.

The Mac and the console must be on the **same network**. For a show, the most
reliable setup is a cable (or a small switch) between the Mac and the console's
network port, with fixed addresses on both:

**On the console** (DM5 / DM5 Compact / DM7 / DM3): SETUP → NETWORK → the address
**For Mixer Control** (the one DM Editor and StageMix use). Set it to a fixed
address, for example **192.168.10.16**, subnet mask **255.255.255.0**.

**On the Mac:**

1. System Settings → **Network**.
2. Click the wired adapter connected to the console (for example "USB 10/100/1000
   LAN" or "Thunderbolt Ethernet"), not Wi-Fi.
3. Click **Details…** → **TCP/IP**.
4. **Configure IPv4:** Manually. **IP address:** 192.168.10.20 (any free address
   from 192.168.10.2 to 192.168.10.254). **Subnet mask:** 255.255.255.0.
   Leave **Router** empty, so your internet keeps using Wi-Fi.
5. Click **OK**.

Then in OpenLiveDAW, **Setup → Console → Find console**. Your console appears as
a row such as *DM5 Compact · 192.168.10.16*; tap it to connect.

If Find console shows nothing, the usual causes are: the Mac and the console are on
different networks (for example 192.168.0.x and 192.168.10.x), the console is set to
DHCP with no router on the cable (it then picks a 169.254.x.x address), or the cable
or switch is not connected. More detail: [console-yamaha.md](console-yamaha.md).

## 5. Prepare the Mac for a show

- **Keep it awake:** System Settings → **Battery** → **Options…** → turn on
  **Prevent automatic sleeping on power adapter when the display is off**
  (on a desktop Mac: System Settings → **Energy**). Run on mains power.
- **Recording drive:** a fast SSD formatted as APFS (in Disk Utility). Avoid
  exFAT and network drives for multitrack recording.
- **Keep Spotlight off the recording drive** (optional, saves disk activity):
  System Settings → **Spotlight** (or **Siri & Spotlight**) → **Spotlight Privacy…** (named **Search Privacy…** on some versions) →
  **+** → choose the recording drive or folder.
- Close other audio applications, and set Dante Virtual Soundcard or the console to
  the sample rate you want to record at. OpenLiveDAW never resamples and never
  changes a network device's sample rate; Setup shows the rate each device is
  running at.

## 6. First recording

1. **Setup:** pick the audio device (Dante Virtual Soundcard, or the console's USB
   connection), check the sample rate, tap **Open device**. The meters should move.
2. **Session:** **New session**, choose a folder on the recording drive, set the
   number of tracks, the sample rate and the timecode frame rate, tap **Create**.
3. Optionally connect the console (section 4): track names and colors fill in.
4. Tap **RECORD**. Use **+ MARKER** during the show and **LOCK** so the recording
   cannot be stopped by accident.
5. Tap **STOP** and confirm. Each track is a Broadcast WAV in the session's
   `Audio` folder.

For virtual soundcheck, use the **Tracks** view: tap the ruler to move the
playhead, drag in the loop strip to set a loop, and press **PLAY**. Audio only
goes to the outputs while PLAY is active. **Session → Export** writes an AAF, a
Reaper project or a marker list to the session's `Exports` folder.

## Try it without any hardware

- **Simulated device:** in Setup choose **Sim 64**. It sends test tones on 64
  channels and records real files, so you can rehearse the whole routine.
- **Demo mode:** the whole interface on a simulated 48-track show; nothing is
  written to disk.

  ```sh
  /Applications/OpenLiveDAW.app/Contents/MacOS/openlivedaw --demo
  ```

## Updating and uninstalling

- **Update:** download the newer `.dmg` and drag OpenLiveDAW onto Applications
  again, choosing **Replace**. Your sessions are not touched. You may need to
  repeat section 2 once for the new version.
- **Uninstall:** drag **OpenLiveDAW** from Applications to the Trash. Sessions stay
  wherever you saved them.

## Reporting a problem

Open an issue on [GitHub](https://github.com/armio/OpenLiveDAW/issues) with: your
macOS version and Mac model, the audio device with its channel count and sample
rate, the console model and firmware if relevant, what you did and what happened.
For recording problems, attach the session's `.oldaw` and `.oldaw.journal` files
(not the audio).

## Building from source

```sh
xcode-select --install                 # Apple's command line tools
curl https://sh.rustup.rs -sSf | sh    # Rust
git clone https://github.com/armio/OpenLiveDAW && cd OpenLiveDAW
cargo run --release -p oldaw-app       # add -- --demo for demo mode
scripts/bundle-macos.sh                # optional: makes dist/OpenLiveDAW.app and a .dmg
```
