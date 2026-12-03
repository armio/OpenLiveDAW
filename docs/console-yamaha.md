# Yamaha console link (DM5 Compact, DM5, DM7, DM3)

OpenLiveDAW can follow your Yamaha console while it records:

- **Track names** follow the console's channel names.
- **Track colors** follow the channel colors (each console color maps to the nearest
  color of the app's palette: Blue, Orange, Yellow, Purple, Cyan, Magenta, Red, Green,
  Sky, Pink; "Off" becomes Gray).
- **Scene markers**: when you recall a scene while recording, a marker named
  `Scene 12 Encore` (number and title) appears at the record head.

Track 1 follows input channel 1, track 2 channel 2, and so on. A track you renamed or
colored by hand keeps your name/color. To hand it back to the console, tap the track's
color chip (or use Select, then Color) and press **Follow console**.

The link never touches the console: it only reads. It cannot disturb a recording: if the
console is unplugged or unreachable, recording carries on and Setup shows "Connection
lost, retrying" until it is back.

## 1. Network setup (do this once)

The Mac and the console must be on the **same wired network and the same subnet**.

1. On the console: **SETUP > NETWORK > For Mixer Control**. This is the address the app
   (and DM Editor / StageMix) talks to. Choose **Static IP** and enter, for example,
   `192.168.0.128`, subnet mask `255.255.255.0`.
2. On the Mac: System Settings > Network > your wired (Ethernet/USB/Thunderbolt) adapter >
   Details > TCP/IP: Configure IPv4 **Manually**, address `192.168.0.10`, subnet mask
   `255.255.255.0`, router empty.
3. In OpenLiveDAW: **SETUP > Console**, tap **Find console** and tap the console in the
   list (or tap the host field, enter `192.168.0.128`, press **Connect**).

Nothing has to be switched on in the console for this: the Remote Control Protocol (RCP)
answers on TCP port 49280 as soon as the network is set (verified on your DM5 Compact,
see below).

### Pitfalls you already met

- **Different subnets**: if the console is `192.168.0.128` and the Mac's wired adapter is
  on another subnet (or has no address), the Mac sends the packets to its default route,
  usually the internet router over Wi-Fi, and nothing arrives. Same first three numbers,
  same mask.
- **DHCP without a DHCP server**: on a plain cable or switch nobody hands out addresses,
  so both ends fall back to "link-local" `169.254.x.x` addresses. That can work (your
  console answered at `169.254.145.212`, and the app accepts such addresses), but the
  address changes after a restart and a Mac with two link-local interfaces may pick the
  wrong one. For shows, use **fixed addresses** on the wired adapter as above.
- **Wi-Fi on at the same time** is fine once the wired adapter has its own fixed address
  in the console's subnet.

## Find console

**SETUP > Console > Find console** looks for Yamaha consoles for about three seconds and
lists every one that answers, for example `DM5 Compact · 169.254.145.212` with
`firmware V2.00` under it. Tap a row: its address is filled in and the app connects. The
first time Setup opens while no console is set, the app looks once by itself and offers
what it finds (it says nothing when nothing answers).

How it looks (the Mac never changes anything on the console):

- **Addresses the Mac already knows** (its ARP table, the list `arp -a` prints). This is
  how a console on a `169.254.x.x` address is found: that network is far too large to try
  every address.
- **Every address of each small wired or Wi-Fi network** of the Mac (up to 254
  addresses, for example `192.168.0.1` to `192.168.0.254`).
- **Bonjour / mDNS** and one broadcast ping on the larger networks, so that devices that
  answer show up in the ARP table. Whether the DM consoles answer either is not known yet.

Each address gets a connection attempt on TCP port 49280. Where something answers, the
app sends `devinfo productname` and accepts only the reply `OK devinfo productname "..."`;
only a console that answered that is then asked `devinfo version` and
`devinfo devicename` (the name set on the console). The connection is closed right
away: the console accepts only a few RCP clients, and a running console link is not
affected.

If nothing answers, Setup says so and lists the usual causes: the Mac and the console on
different networks (section 1), the console set to DHCP with no router on the cable (it
then picks a `169.254.x.x` address that the Mac may not know yet; a fixed address is
better), or the cable or switch. Running `nc <address> 49280` as in section 2 tells you
whether the address answers at all.

### The console moved to another address

The app remembers which console it was connected to (its product name, `DM5C`, and the
name set on the console). If the saved address stops answering for about 8 seconds, it
looks for that console on the network every 30 seconds while it stays away:

- exactly one console with the same model and name answers elsewhere: the link switches
  to it and an information message says so ("The DM5 Compact stopped answering at
  169.254.145.212 and was found at 169.254.20.7 ...");
- several do: nothing changes; a message asks you to choose in SETUP > Console, where
  they are listed;
- only other models (or the same model with another name) answer: nothing changes. The
  app never switches to a different console on its own.

Typing a new address by hand forgets the remembered console until the link connects
again.

### Help us find out more (Mac Terminal)

Run these with the console connected and send the output:

```
dns-sd -B _services._dns-sd._udp local.
```

lists every service type announced over Bonjour on the network (quit with Ctrl+C after a
few seconds). If a Yamaha-looking type appears (for example `_yamaha...` or `_rcp...`),
run `dns-sd -B <that type> local.` too.

```
arp -a
```

lists the addresses the Mac knows on each interface (`on en5` and so on), with the
console's address among them once the Mac has talked to it.

## 2. Check it from Terminal before using the app

```
nc 192.168.0.128 49280
```

Then type each line and press Return (each request is one line ending in LF, which
Return sends):

```
devinfo productname
devinfo version
get MIXER:Current/InCh/Label/Name 0 0
get MIXER:Current/InCh/Label/Color 0 0
scpmode sstype "text"
sscurrentt_ex scene_a
```

Expected replies (channel numbers count from 0, so `0` is channel 1):

```
OK devinfo productname "DM5C"
OK devinfo version "V2.00"                                  (format inferred)
OK get MIXER:Current/InCh/Label/Name 0 0 "Kick In"
OK get MIXER:Current/InCh/Label/Color 0 0 "Red"
OK scpmode sstype "text"
OK sscurrentt_ex scene_a 12.00                               (number format inferred)
```

Keep `nc` open and rename channel 1 on the console: a line
`NOTIFY set MIXER:Current/InCh/Label/Name 0 0 "New name"` should appear. Recall a
scene: `NOTIFY sscurrentt_ex scene_a <number>` should appear. Quit with Ctrl+C.

Type the lines into **one** `nc` session; do not open a new connection per line. A
command the console does not know answers `ERROR <command> <reason>`.

## 3. What the app sends (exact RCP lines)

On connect: `devinfo productname`, `devinfo devicename`, `devinfo version`,
`scpmode sstype "text"`,
`sscurrentt_ex scene_a`, then for every channel `get MIXER:Current/<kind>/Label/Name <n> 0`
and `.../Label/Color <n> 0` for InCh (48 on the DM5 Compact), Mix (24), Mtrx (12) and St
(4). On a scene notification: `ssinfot_ex scene_a <number>` (title), then the labels are
read again because a scene can change them. Every 4 s of silence: `devstatus runmode`.

Requests are paced: at most 4 outstanding and one every 5 ms on average (at most 4 back to back after a late wake-up) (the Companion module
uses 5 ms for these consoles), so the first full read takes about one second. One TCP
connection stays open for the whole session; after a drop the app reconnects with a
growing pause (0.5 s up to 10 s). A request without reply is retried once; if the console
answers none of the first channel requests, the app stops asking and Setup says so.

## 4. What is verified and what is inferred

VERIFIED on your DM5 Compact (2026-11, `nc` from macOS at `169.254.145.212`):
- TCP 49280 accepts connections; `devinfo productname` + LF answers
  `OK devinfo productname "DM5C"`. The app maps `DM5C` to the DM5 Compact profile.

VERIFIED from Yamaha documents (files in the research folder):
- RCP wire format: one ASCII line per command ending in LF, strings in double quotes with
  `\"` and `\\` escapes, replies `OK`/`ERROR`, change notifications `NOTIFY`, error codes,
  `devinfo productname/version`, `devstatus runmode` (Yamaha "MTX/MRX/XMV Remote Control
  Protocol Specifications V4.0.0", sections 3.1, 3.3, 3.5.1; same protocol family).
- Channel counts: DM5 Compact 48 inputs, DM5 60, DM7 120, DM7 Compact 72; 24 mixes on
  DM5 (48 on DM7), 12 matrices, 4 stereo channels (DM Series OSC Specifications V2.0.0,
  table "Max Channel Numbers"; DM5 specs page: 24 mix, 12 matrix, 2 stereo buses).
- Colors: Blue/Green/Orange/Pink/Purple/Red/SkyBlue/Yellow/Cyan/Magenta/Off, and the
  parameter names `MIXER:Current/InCh/Label/Name` and `.../Label/Color` (DM Series OSC
  Specifications V2.0.0, "Label Color" notes; OSC uses the same parameter IDs).
- Console network address: SETUP > NETWORK > "For Mixer Control", DHCP or Static IP (DM
  OSC specification 1.2, DM7 reference manual "NETWORK (For Mixer Control) screen").
- OSC (UDP 49900, up to 4 controllers) can only *set* parameters and recall scenes; it has
  no documented way to read names or report changes, so the app does not use it.

INFERRED (from the open-source Bitfocus Companion Yamaha RCP module, which lists
"DM7/DM5 Console" and "Support DM7 & DM5 v2", and from the MarkerMatic tool):
- The `get`/`NOTIFY set` lines for label names/colors on the DM5 (Companion's DM7
  parameter list; the DM5 shares the DM7 protocol in Companion).
- Scene commands `scpmode sstype "text"`, `sscurrentt_ex scene_a`,
  `ssinfot_ex scene_a <n>` and the `NOTIFY sscurrentt_ex` notification, and the reply
  layout `OK ssinfot_ex scene_a 12.00 "12.00" "Encore" ...` (the app also accepts the
  other layouts these tools disagree on).
- Whether the DM5 sends `NOTIFY set` for names changed by a scene recall (the app reads
  them again after a recall anyway).
- How many RCP clients the console accepts at once (DM Editor and StageMix use the same
  port).
- `devinfo devicename` (the name set on the console, "Device Label" in Companion): the
  Companion module sends it to every console model, including "DM7/DM5"
  (`src/variables.ts`). Its exact reply on the DM5 is not verified; a console that
  refuses it is still found and followed, by model only. No RCP command for a serial
  number appears in the Companion module, so the product name plus this name is the
  identity the app remembers.
- Whether the console announces itself over Bonjour (see "Help us find out more").

Not possible without Yamaha: Nuendo Live's "Control Integration" (record-arm, markers
from the console surface) uses Yamaha/Steinberg's own extension, not RCP. Virtual
soundcheck is switched on the console (PATCH > Recording patch > Virtual Sound Check
button), not by the app.

## 5. First test checklist

1. Network as in section 1; `nc` check as in section 2.
2. Open a session with as many tracks as you use inputs. SETUP > Console > host >
   Connect. Within a few seconds Setup shows **Connected** and "DM5 Compact, firmware
   ... : 88 channel names in sync".
3. Tracks: names and colors match channels 1-N.
4. Rename channel 3 and change its color on the console: the track follows within a
   second.
5. Rename track 4 in the app, then rename channel 4 on the console: track 4 keeps your
   name. Color chip > Follow console: it takes the console name again.
6. Record, recall a scene: a `Scene <number> <title>` marker appears.
7. Pull the network cable while recording: recording continues, Setup shows the link
   lost; plug it back: Connected again, names re-read.

### If names do not appear, send back

- What Setup > Console shows (a screenshot).
- The full output of the section 2 `nc` session (all lines you typed and every reply),
  including what appears when you rename a channel and recall a scene.
- The app's log: quit the app, start it from Terminal with
  `OLDAW_LOG=info /Applications/OpenLiveDAW.app/Contents/MacOS/openlivedaw` and send the
  lines that mention "console".
