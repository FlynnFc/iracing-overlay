# race-tools — manual

Installing, running, configuring and building. For what the overlay *does*, with
screenshots, see the [README](../README.md).

Windows apps for iRacing, written in Rust:

- **race-launcher.exe** — one double-click starts your session stack:
  iRacing UI, Trading Paints, Crew Chief, Coach Dave Delta, your wheel base's
  software, the overlay below, and anything else you tick on the overlay's
  **Launcher** settings page (skipping whatever is already running). It finds
  the programs on your machine itself.
- **race-overlay.exe** — a transparent, click-through overlay drawn over
  iRacing, with four draggable widgets and a wheel-driven black box. The
  Normal theme follows `plans/standings-and-blackbox-redesign.md`:
  ink cards, three type faces (Inter for text, IBM Plex Mono for lap times,
  Barlow Condensed for a number that stands alone), one colour per meaning
  (amber is *armed*; a planned quantity is hatched), and nothing slanted.
  - **Standings** — one card in three bands: class sections (car count,
    class SOF) with each class's leaders plus a window around your own
    position — the top three, then the car ahead of you and the car behind;
    their timing (gap, fastest, last); and, in endurance mode, their
    strategy — a stint bar, completed pit stops, the projected net
    position — over a strategy line that says laps left, stops to go,
    projected finish, and whether a rival is on fewer stops. A status
    gutter sits outside the card. Before a race starts the header shows the
    grid: how many cars are out of how many, and the time left to grid where
    iRacing publishes one.
  - **Relative** — the closest cars ahead and behind, with car numbers,
    each driver's national flag (the one on their iRacing profile, also
    shown in the Standings), license and iRating badges, lap-status
    coloring, and a race-clock
    footer. The iRating badge's projected change rates the whole entry
    list, so it holds still on the grid while cars are still arriving. The
    gutter beside each row marks a car under a black flag: a black flag on
    white for a slowdown warning, on black for a penalty to serve, the
    meatball for a car that has to pit for repairs, and `DQ` — and a car's
    trips off the track, as a skid mark with a tally.
  - **Radar Bars** — a map of the track beside you, one per side, drawn to
    scale in car lengths. Your own car is framed at the middle by two bumper
    bars a car length apart; the cars around you are blocks of the same
    length, so the part of one that is level with you lights up and overlap
    is something you see rather than something you work out. Colour is
    urgency, not direction — slate for a car with room around it, amber
    inside a car length, red once it overlaps, at which point the inboard
    edge of that bar lights as a solid rail. A streak off each block shows
    where that car was a moment ago, so closing and dropping back read as a
    length and a direction. Invisible until something is actually alongside.
  - **Faster Class** — a card that appears only when a car from a quicker
    class is coming up behind you, in a multi-class session: its class on a
    block of the class's colour, the car number and driver, the gap in
    seconds, and the same gap as a block sliding along a bar toward a marker
    that is you. Amber inside the warning distance, red once it is close,
    flashing until it is alongside, and gone once it has gone by. When the
    closing rate is steady enough to say, a line under the state reads
    `on you in ~9 s`. Both distances are yours to set, in seconds of gap,
    and take effect as the sliders move. Never appears in a single-class
    race, and doesn't need setting up: which class is quicker comes from
    iRacing's own class ranking, falling back to the quickest lap each class
    has actually set.
  - **Black box** — six pages on one card, paged from the wheel or by
    clicking the tab rail across the top: the Relative above, Fuel (one
    **Next stop** control to set litres and arm refuelling, above the tank
    and range; turn the wheel to change the amount, press to arm or skip.
    Auto Fuel owns the amount while enabled), Tires (each corner's
    pressure to set over what came off it at the last stop: the tread as
    three bars, wear, hot pressure; and, on a car with a choice, which
    compound goes on), Pit Window (which lap to box on, with
    the traffic and the fuel saving each lap either side would cost), In-Car
    (brake bias as a bar, ABS, TC, map, dash page) and Weather. Every control
    the wheel reaches can be clicked too.

  Panels are click-through and draggable; drag positions persist
  automatically. The overlay keeps out of the taskbar and alt-tab — there is
  nothing to switch to — and lives in the notification area instead; its
  native tray menu has **Open Settings** and **Quit Race Overlay**. Left-clicking
  the icon opens Settings directly. General has an enable/disable switch and a
  Configure shortcut for each widget.

  General > **Theme** offers **Normal** (compact neutral panels, a gold player
  row and white rating badges edged in the driver's licence colour),
  **Retro F1** (silver timing strips, yellow position blocks and italic labels)
  and **Modern WEC** (indigo timing rows, manufacturer blocks, condensed type
  and cyan accents). F1 and WEC also use flat broadcast-style black box pages.
  Changes apply immediately and save automatically; telemetry and wheel
  controls work across all three. The top-level TOML setting is `visual_theme = "normal"`,
  `"retro-f1"` or `"modern-wec"`.
  Faster Class and Radar Bars also follow the selected theme. WEC presents
  GTP/Hypercar classes as **HYP**, GT3 as **LMGT3**, and retains **LMP2**;
  other class names stay as supplied by the sim. These are display aliases,
  so class positions, grouping and faster-class detection are unchanged.

  **Open Settings** opens a window over the overlay with every option below in
  it — show/hide and scale per panel, the Relative's car counts, the
  Standings' class and endurance options, the radar range,
  the Faster Class warning and alert distances,
  Auto Fuel and its margin. Layout, Content and Columns/Pages tabs keep controls
  separate. Selecting a widget previews only that widget at its saved position;
  switching pages keeps your placement. General also has *Reset all positions* for a panel dragged
  off-screen. Its **Controls** page sets the wheel and keyboard binds: press
  *Bind…* on an action, then the button or key (Escape cancels; whatever was
  already held doesn't count). Changes apply as you make them and save on their own; close
  the window (or press Escape) to make the overlay click-through again.
  Two values — the Standings' pit-lane time loss and the radar's time range
  — feed the telemetry thread at startup and take effect on the next start. On Windows 11 new tray icons start in the hidden
  overflow (the `^` chevron); drag it onto the tray to pin it.

## Installing

Download `iracing-overlay-<version>-windows-x64.zip` from the
[latest release](https://github.com/FlynnFc/iracing-overlay/releases/latest),
extract it anywhere (say `C:\iracing-overlay`), and run `race-overlay.exe`. That's
the whole install — the zip carries everything the apps need, and all settings
live in `%APPDATA%\race\`, so replacing the folder with a newer release loses
nothing.

Two Windows things to expect on first run:

- **SmartScreen** may warn about an unrecognised app, because the exes aren't
  code-signed. *More info → Run anyway.*
- The tray icon starts in the hidden overflow (the `^` chevron next to the
  clock); drag it onto the taskbar to pin it. The overlay lives there — the
  native tray menu opens Settings or quits. Widget visibility is on the General page.

The overlay can be started before or after iRacing — it waits idle until the
sim is running and reconnects if it restarts. `race-launcher.exe` optionally
starts your whole session stack (iRacing UI, Crew Chief, Trading Paints, …)
in one double-click; see below.

To build from source instead, install Rust from [rustup.rs](https://rustup.rs)
and see [Building](#building).

## Usage

Double-click the **iRacing Launcher** desktop shortcut, search **"Race
Launcher"** in the Start Menu, or run `target\release\race-launcher.exe` with
this folder as the working directory.

The launcher starts the overlay too, so no separate step is needed. To run it
on its own, `target\release\race-overlay.exe` works before or after iRacing —
it waits idle until iRacing is running and reconnects automatically if
iRacing restarts.

Which programs the launcher starts is set on the overlay's **Launcher**
settings page (tray icon → Settings…): a list of the programs sim racers run
alongside iRacing, each found on this machine automatically where it can be,
with a tick to start it or not, **Browse…** to point at one it couldn't find,
and **Add a program…** for your own. Rows start in the order shown; the
overlay is last so its window comes up on top. Tick **Also start the ticked
programs when the overlay starts** to get the same from double-clicking
`race-overlay.exe` alone.

### Head tracking

Turn your head to look into corners, with a webcam and no TrackIR hardware:
**Settings → Head Tracking**, then **On** on the status card. iRacing reads
it through the TrackIR client interface, so nothing changes in the sim's own
settings, but the sim reads that link only when it starts — switch head
tracking on, then start (or restart) iRacing. The page says when a restart
is needed.

- The camera sits on top of the screen, roughly centred, 60–90 cm away. The
  first steady second of looking ahead sets the centre; **Recentre** counts
  3-2-1 so you can look back at the horizon, then sets it again (so does a
  wheel button bound to *Recentre head tracking* on the Controls page, or
  iRacing's own recentre).
- **Set up** walks through calibration one screen at a time — the camera,
  the centre, how far you look into corners while racing, what looking away
  is, a sip — with a picture of where to look on each. Each step is saved as
  it completes, so it can be left at any point. Enter is the main button,
  Escape leaves.
- **Feel** sets how far the view moves (Subtle, Natural, Immersive) and how
  calm it is (Steady, Balanced, Quick); Natural and Balanced are the
  defaults, and *Custom* shows when the numbers under Advanced match none.
- The view **stays still** when you are not looking: a hand or a bottle over
  your mouth freezes it (the chip says `DRINK`), and looking down at the wheel,
  turning far away or leaving the frame eases it to centre (`AWAY`). The
  `HEAD` status chip shows which, or `NO CAMERA`, `NO LINK` or
  `SIM NOT POLLING` when something is missing.
- Yaw, pitch and sideways lean are on by default; roll and the vertical and
  forward axes are off. Under **Advanced**, every axis has a deadzone, gain,
  input limit and output cap, one expo curve and the smoothing are shared,
  and the camera, the calibration bars and the link to iRacing are there too.
- iRacing ignores TrackIR data in VR.

Switching head tracking on points the `NaturalPoint` registry value
`HKCU\Software\NaturalPoint\NATURALPOINT\NPClient Location` at the overlay's
folder, where `NPClient64.dll` ships beside `race-overlay.exe`. If a real
TrackIR or opentrack install was pointed there, the page says so, and
switching head tracking off puts it back. Two things follow from the DLL
living in the overlay's folder:

- **Update the overlay with iRacing closed.** The sim keeps `NPClient64.dll`
  loaded while it runs, so the file cannot be replaced until it exits.
- **An antivirus may flag `NPClient64.dll`**, as some have flagged other
  TrackIR-compatible clients: it is a small DLL another program loads, which
  is what heuristics look for. It is signed with the same certificate as the
  exe; restore it from quarantine or add an exception.

Camera frames stay in memory for one step and are never written or sent
anywhere; the settings page's preview exists only while that page shows it.
The one exception is yours to make: *Save my eye crops for tuning* on the
setup assistant's Check step (off by default, never saved as on) keeps, while
you follow the dots, two 64×64 pictures of your eyes per frame and the
numbers behind them in `%APPDATA%\race\eye-recordings\` — never your face or
your screen, never anywhere else. Delete the folder whenever you like.

Console diagnostics, from a terminal in the overlay's folder:

```
race-overlay.exe --head-link-status   # registry, DLL, and whether iRacing is polling
race-overlay.exe --head-sweep=yaw     # no camera: sweeps one axis for 30 s (yaw, pitch, roll, x, y, z)
race-overlay.exe --head-dump=60       # the whole pipeline, headless: fps, stage times, state, pose, eyes
race-overlay.exe --head-dump=60 --head-dump-csv=eyes.csv   # the same, every frame written to a file
race-overlay.exe --head-cameras       # every camera and every format it offers
race-overlay.exe --head-bench         # each network 200 times, against the 12 ms budget
race-overlay.exe --head-eval-eyes=<dir>   # fits both eye models on a recording of Follow the dot
```

`race-overlay.exe --head-record-eyes=<dir>` starts the overlay itself with
the eye recording on, into `<dir>` instead of the default folder; each run of
the dots makes a session folder inside it, which `--head-eval-eyes` reads
(given the folder, it takes the newest session).

`--head-dump` never writes the link, so it can run beside an overlay that is
tracking; `--head-sweep` refuses to while one is. The dump always reads the
eyes and ends with a measurement of them: how often both were seen, their
noise, and the span they covered.

**Eyes.** *Show where I'm looking* on the Head Tracking page draws a marker
where the overlay thinks your eyes rest — a ring for the raw estimate, a dot
for where they settle, a cross for where your head points. It changes nothing
the sim sees. The eyes are read by Google's MediaPipe Iris on a crop of each
eye cut from the camera's full-resolution picture, and turned into a point on
the screen through a model of each eyeball; while they are read, head
tracking runs the Accurate landmark model whatever Quality says. *Set up*
ends with *Follow the dot* (ten dots on your screen, about half a minute) and
*Check*, which says in degrees how close the fit lands on dots it did not
see. If that is 2.5° or better and inside the lean's dead zone, *Use my eyes*
switches them on: eyes off the screen then count as looking away, and the
view leans a little toward where they rest (Subtle ±5°, Natural ±10° at the
screen's edges, nothing in the middle third). A calibration from before
2026-10-11 is not carried over: the eyes are read differently now, so follow
the dots once more.

## Configuration

- `%APPDATA%\race\launcher.toml` — `race-launcher`'s program list, written
  by the overlay's **Launcher** settings page. A catalogue row is `id`,
  `enabled` and, once chosen or confirmed, `path`; a program you added is
  `name`, `path`, `enabled` and optional `args`. Rows are in start order.
  [`config.toml`](config.toml) is the older list beside the exe: it is read
  once to seed `launcher.toml` if that doesn't exist yet, then ignored.
- `%APPDATA%\race\race-overlay.toml` — `race-overlay`'s settings: each
  widget's position, `visible` flag (also set on Settings > General), and
  `scale`, plus how many cars Relative
  shows ahead/behind, the Radar Bars' `range_ms`/`car_length_m`/`range_cars`,
  and the wheel binds (set from the settings
  window's Binds page, or by `--bind <action>` for scripting). Created
  automatically on first run/drag; no need to hand-author it.

  Changes merge against the latest file, so another overlay or `--bind` process cannot undo unrelated
  settings. Writes use a process lock and atomic replacement, retry after a save failure, and flush on
  normal exit. A save failure appears in Settings. `race-overlay.exe --check-config` diagnoses loading
  and reports the Relative layout and bind count without printing the relay URL or invite.

  Deliberately outside the repo: it used to live beside the exe in
  `target\release`, where a `cargo clean` — or deleting `target\` to force a
  rebuild — took every bind and panel position with it. An older file found
  there is moved into place automatically on the next run and the original
  renamed to `race-overlay.toml.moved`.

  `[radar] car_length_m` (`4.7`) is both the scale the bars are drawn at and
  where overlap begins, since the SDK publishes no car length. Raise it for a
  prototype, lower it for something short, and the widget gets correspondingly
  more or less cautious. `range_cars` (`3.0`) is how much track each half of a
  bar covers, in those car lengths: lower magnifies the overlap zone further,
  higher warns earlier of cars that aren't a factor yet. `range_ms` (`500`) is
  separate — it is how close in relative time a car has to be to register at
  all, and cars inside it but outside `range_cars` draw as a pip at the end of
  the bar rather than being clamped to it. `show_numbers` (`false`) prints each
  car's clear gap in metres beside it.

  `[faster_class] warn_secs` (`4.0`) is how many seconds behind you a car
  from a quicker class is when the card appears, and `alert_secs` (`1.5`)
  how close it is when the card turns red; the alert can never be set
  further out than the warning. `flash` (`true`) pulses the red between full
  and dimmed. Both distances are in seconds of relative gap — the same figure
  the Relative prints beside each car — and apply as they are changed.

  `hide_in_garage` (`true`) drops the panels while the car is in the garage,
  so they don't cover the setup screen; they come back as the car goes out.
  `only_show_when_iracing_focused` (`true`) does the same while you're
  alt-tabbed into another app. Layout mode and `--demo` override both.

  `[standings] show_other_classes` (`false`) adds a section per class the
  player isn't in, each showing just its leader. Off, the panel is the
  player's own class alone.

  `[standings] spectator_full` (`false`) expands the table while watching a
  spectator camera or a team-mate drive. The expanded view includes every
  classified car in the selected class sections: the watched class alone by
  default, or every class when `show_other_classes` is on. Its headings stay
  fixed above one shared scroll area, so the driver, timing, strategy and
  status columns remain aligned. Click **FULL** in the interactive standings
  heading to change the saved choice; it becomes **COMPACT** while expanded.
  `[standings] full_rows` (`16`, clamped from `8` to `30`) controls how many
  driver rows fit before the panel scrolls.

  `[standings] gap_mode` is `"leader"`, `"next-classified"`, or `"auto"`. Auto alternates GAP and INT
  every `[standings] gap_auto_seconds` (`5`, clamped from `1` through `120`) and marks the live heading
  **AUTO**. Settings → Standings → Content selects the mode and enables the interval control for Auto;
  clicking the GAP/INT/AUTO heading cycles all three. INT compares consecutive classified cars in the same
  class, including cars on different laps.

  GAP keeps the full time deficit to the class leader even when a car is lapped:
  `+18:07` with a small, muted `7L` means 18 minutes 7 seconds behind, including
  those seven laps. Values below a minute keep tenths; longer gaps use `m:ss`
  or `h:mm:ss`. Hover for the full seconds value and lap deficit. Fresh scoring
  supplies the measured total; a live track-progress estimate is prefixed `~`.
  If neither source is usable, the time shows `-` while the lap label remains.
  The column stays the same width in GAP, INT and Auto.

  An unrendered car keeps its official scored position if live position data is unavailable. `TOW`
  requires a positive `PlayerCarTowTime` for the player's own car and shows time remaining. No rival
  tow is inferred from a renderer blink or disconnect. Relative still requires current nearby-car data;
  it does not invent a live relative gap for an absent car.

  `show_off_tracks` (`true`) counts each car's trips off the track and
  shows the tally in the Standings and Relative gutters: the skid mark lights
  orange while a car is off, and stays as a quiet chip with the count once it
  is back. Also on the settings window's General page.

  `show_flags` (`true`) draws each driver's national flag — the one on their
  iRacing profile — before their name in the Standings and Relative. A
  driver who hasn't picked one gets an empty slot, so names stay in one
  column. Also on the General page.

  In a team race, the iRating pill can carry one to three tiny chevrons. Green
  up chevrons mean the current driver ranks stronger within drivers seen for
  that entry's team; red down chevrons mean the reverse. The rank starts from
  iRating, then uses clean completed-stint average pace once at least two
  known drivers have measured stints. Hover the rating for the current rank,
  basis, and every known team driver with their iRating and clean average when
  available. The list says **drivers seen so far** because iRacing does not
  publish a full team roster; a solo or unranked entry shows no extreme mark.

  `[blackbox] tyre_bars` (`"temps"`) is what the three bars on each wheel of
  the Tires page show, from the last stop: `"temps"` for the carcass
  temperature at each tread position, judged against the tyre's own mean, or
  `"wear"` for the tread remaining at each. Also on the settings window's
  Black box page.

  **Wets and slicks.** On a car with more than one compound, the Tires page
  has a compound button. Press it to move to the next one, `DRY` or `WET` on
  most cars. The overlay asks iRacing for that compound and ticks all four
  tyres, because a compound picked with no tyres ticked never goes on. The
  button fills when the next stop will change what is on the car, and it
  always shows what iRacing's own pit box holds, so if the sim turns a change
  down the button does not move. Going back to the compound already fitted
  leaves the tyre ticks as they are; clear them with **All four** if you no
  longer want tyres. From the wheel it is the last control on the page, one
  step back from **All four**, and only a press changes it. It is hidden for
  a crew member watching the car, and on a car with one compound. A team
  tyre policy will not untick tyres while a compound change is waiting.

  **Pit window stop times.** The Pit Window prices a stop from the pit lane
  time measured in your car plus the service. iRacing's default rules fuel a
  sports car first and change its tyres after; under its IMSA, NEC and DTM
  rules both happen at once. The overlay reads which rules the session runs.
  Four tyres count as 20 seconds on a sports car (7.5 under DTM rules), which
  is iRacing's figure for GT3, prototypes and GT Cup cars. GT4 and touring
  cars take longer, 35 and 40 seconds, so their stops are priced short.

  `[standings] show_stint_laps` (`true`) prints each car's current stint
  length, in laps, beside its stint bar in the strategy band. The **Stops**
  column counts completed pit stops: one completed service reads `1`.

  A plain stint value and solid bar are observed. `~12` is one inferred age;
  `~9–15` is an inferred range, and its bar is hatched. `?` means no
  observed or defensible inferred boundary exists. Hover an inferred row to
  see whether lap timing, a driver change, or a strategy prior supplied the
  estimate. A driver change establishes a service visit, not fuelling; a
  strategy prior explicitly assumes typical refills. Completed stops remain
  observed counts in every case.

  `[standings] endurance_mode` is `"auto"` by default: the strategy band
  (stint, completed stops, projected net position) appears once a race is
  seen to need more than one stop. `"on"` also shows stint and stop counts
  in practice; `"off"` hides the band. The summary below appears in races
  regardless of this setting and labels future estimates **STOPS TO GO**.
  Practice and qualifying never project stops to the end of their timer.

  NET estimates class order after all expected stops through the race finish. `~NET` indicates that a
  class projection depends on scoring data for an unrendered car or an inferred stint boundary. When
  remaining stops have a range, the summary prints that range; a NET result can stay withheld until it
  resolves. Unknown progress or an ongoing pit visit can also withhold NET until the evidence is usable. See [NET calculation](net-position.md) and
  [stint tracking](stint-tracking.md) for assumptions.

  Relative's `OUT` badge lasts from a confirmed pit exit to the next lap crossing. A car blinking out
  alone cannot trigger it. SOF is latched from the available session roster and stays fixed for that
  session; it is an estimate, not a downloaded official results value.

  Every widget is laid out at the exact pixel size of its design mockup, so
  `scale = 1.0` reproduces the design. Set a panel's `scale` to resize it —
  sizes are multiplied at layout time, so text stays sharp rather than being
  resampled.
- `assets/icon.ico` / `assets/icon.png` — the executable and tray icon,
  embedded at build time by [`build.rs`](build.rs); `assets/icon.svg` and
  `assets/icon-small.svg` are the sources (the small one is what the 16 and
  24 px sizes in the `.ico` are drawn from).
- `assets/fonts/` — Inter, IBM Plex Mono and Barlow Condensed, each with its
  OFL licence, embedded into the overlay at build time.
- `assets/models/` — head tracking's face-detection and landmark networks,
  from OpenSeeFace (`mnv3_detection_opt.onnx`, `lm_model3_opt.onnx` for
  Accurate, `lm_model0_opt.onnx` for Fast), with their BSD licence
  (`LICENSE-OpenSeeFace.txt`). Read at runtime; see `[head]` in
  `race-overlay.toml` for the settings, all of which the Head Tracking page
  edits.
- `assets/logos/` — manufacturer marks for the Standings and Relative, every
  brand in four shapes (icon, badge, horizontal, wordmark) and two inks
  (white, brand colour), one folder per variant, looked up beside the exe
  and then in the working directory. Which variant draws is chosen on the
  **Logos** settings page — a style for every brand at once, colour where it
  reads on the dark ground, and per-brand overrides — and saved under
  `[logos]` in `race-overlay.toml`. `manifest.toml` in the folder holds the
  default pick per brand. Add a brand by dropping in
  `<lowercase-hyphenated-name>.svg`; cars with no matching file fall back to
  a short text abbreviation. See [`assets/logos/README.md`](assets/logos/README.md).

## Team sync before an endurance race

Every member should run the same build (sync protocol 8). Use the Copy/Paste controls or Ctrl+A/C/V/X
for the relay URL and invite. Changing either reconnects. Only the seated driver publishes private fuel
and tyre readings; they disappear from spectator pages after five seconds without fresh data. A teammate
watching the team car receives the same synced pages as a spectator. Watching a different car cannot show
the team car's tank under that car's name.

The relay and surviving clients retain the shared ledger in memory. Rejoining clients request missing
history; a surviving replica can repair a restarted relay. Recovered commands never operate the pit box,
and live commands expire after two seconds. Practice, qualifying and race use separate rooms.
Rival public stop/stint history remains local, and a simultaneous restart of all holders loses shared
history. Run the [live rehearsal checklist](endurance-audit.md#live-rehearsal) before the event.

## Comparing against the design mockups

```
target\release\race-overlay.exe --demo
```

Renders every widget against a fixed snapshot built from the data in the
`design mocks/` images — the same drivers, lap times, gaps and weather — so
the widgets can be put side by side with the images they were designed from
without iRacing running. Demo mode also ignores the
`only_show_when_iracing_focused` setting, so the panels stay visible while
you look at the mockups.

Both binaries read and write `%APPDATA%\race\`: `launcher.toml` for the
launcher's list and `race-overlay.toml` for the overlay. `race-launcher
--dry-run` prints what it would start without starting anything.

## Building

```
cargo build --release
cargo test
```

Binaries land in `target\release\`: the two exes and `NPClient64.dll`, the
TrackIR client head tracking needs beside `race-overlay.exe` (the repository
is a Cargo workspace; `crates/npclient` builds the DLL and `crates/head-link`
is the shared-memory layout both sides use). CI builds and tests every push
(`.github/workflows/ci.yml`), and pushing a version tag (`git tag v0.2.0 &&
git push origin v0.2.0`) builds and publishes a release zip automatically
(`.github/workflows/release.yml`).

### Local Windows signing with DigiCert

[`scripts/sign-windows.ps1`](../scripts/sign-windows.ps1) signs existing binaries
using DigiCert Software Trust Manager / KeyLocker credentials. It does not build
or publish anything and does not require signing in to the DigiCert desktop app.

Install DigiCert's signing tools **including the KSP component** and Windows SDK
SignTool. Both `smctl.exe` and `signtool.exe` must be on `PATH`. If
`smctl windows ksp list` does not list `DigiCert Signing Manager KSP`, install the
KSP component and run `smctl windows ksp register` in an elevated terminal.

Copy [`.env.example`](../.env.example) to `.env` and fill in `SM_HOST`, `SM_API_KEY`,
`SM_CLIENT_CERT_FILE`, `SM_CLIENT_CERT_PASSWORD`, and
`WINDOWS_CERTIFICATE_THUMBPRINT`. The `.p12` file authenticates you to DigiCert;
the thumbprint identifies your **code-signing certificate**, whose private key
stays with DigiCert. Use your region's clientauth URL for `SM_HOST`.

From PowerShell at the repository root:

```powershell
# Check credentials and tools without signing a file.
.\scripts\sign-windows.ps1 -CheckOnly

# Sign the binaries after your local build, the head-tracking DLL included.
.\scripts\sign-windows.ps1 -Path .\target\release\race-overlay.exe, .\target\release\race-launcher.exe, .\target\release\NPClient64.dll

# Or use credentials stored outside this checkout.
.\scripts\sign-windows.ps1 -EnvFile C:\private\signing.env -Path .\target\debug\race-overlay.exe
```

The helper reads only those five settings, disables desktop authentication with
`SM_DYNAMIC_AUTH=false`, syncs the signing certificate if it is absent from the
current-user Windows store, and signs with SHA-256 plus a DigiCert timestamp.
It verifies each signature, signer thumbprint, and timestamp, and stops on errors.
Signing updates each input file in place; if a later file fails, earlier files
remain signed. Sign before creating the ZIP or calculating download checksums.

Values in `.env` override the current process environment. Missing settings fall
back to process variables; `.env` is optional when all five are already set.
Relative client-certificate paths resolve beside `.env`. Values are literal:
Windows backslashes and `$` are preserved; single or double quotes are supported,
and inline comments require whitespace before `#`. Use quotes for values with
leading/trailing spaces or a literal ` #`. Multiline values and interpolation
are not supported. The process environment is restored after the helper exits.
`.env` files and private `.p12`/`.pfx` files are ignored by Git and must not be
included in distributed packages.

References: [DigiCert environment settings](https://docs.digicert.com/en/software-trust-manager/client-tools/customize-tool-settings.html)
and [SignTool signing with DigiCert KSP](https://docs.digicert.com/en/software-trust-manager/code-signing/sign-with-third-party-signing-tools/windows-applications/sign-authenticode-files-with-signtool-using-ksp-library.html).
