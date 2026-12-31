<div align="center">

<img src="assets/icon-256.png" width="96" alt="ColorMetr icon">

# ColorMetr: monitor calibration with your iPhone

**Free, open source display color calibration for Windows 10 and 11.<br>
Your iPhone's camera does the measuring, so you need no colorimeter.**

[![Latest version](https://img.shields.io/github/v/release/promptsmithy/ColorMetr?label=version&color=4a7bff)](https://github.com/promptsmithy/ColorMetr/releases/latest)
[![GPL 3 licence](https://img.shields.io/badge/licence-GPL_3-4a7bff)](LICENSE)
![Windows 10 and 11, iOS 16 or later](https://img.shields.io/badge/runs_on-Windows_10%2F11_%2B_iOS_16-4a7bff)

[**Download**](https://github.com/promptsmithy/ColorMetr/releases/latest) ·
[Install](#install) ·
[Calibrate](#calibrate) ·
[Several monitors](#several-monitors) ·
[Questions](#questions) ·
[Problems](#problems)

<img src="docs/windows.png" width="720" alt="ColorMetr on Windows showing a calibrated monitor, with color cast, gamma and white point before and after">

</div>

Does your monitor look too blue, too yellow or washed out, or do your two monitors not match?
ColorMetr shows a series of colours on the PC and measures them with your phone. It then corrects the
picture and measures again to check the result. It takes about two minutes.

- **Neutral greys and the right brightness curve (gamma)**, corrected for each monitor
- **Too strong colours toned down** on Windows 11, for monitors that show more than sRGB
- **Two or more monitors made to match**, equally bright, using their own brightness setting
- **Corrections that stay on**, also after a restart or a game
- **Private:** no account or tracking, and pictures never leave the phone

### What to expect

A phone is not a lab instrument. For print, photo and video work, use a hardware colorimeter.
ColorMetr is for everyone who does not have one.

| Good at | Not able to do |
|---|---|
| Removing colour casts from greys | Certified or professional colour accuracy |
| Correcting the brightness curve (gamma) | Correcting HDR |
| Bringing white closer to 6500K (approximate) | Measuring absolute brightness |
| Making monitors equally bright | Making different panel types, such as TN and IPS, look identical |

## Install

You need ColorMetr on both the PC and the phone.

### Windows 10/11 (64-bit)

Download `ColorMetr-<version>-x64.exe` from the
[latest release](https://github.com/promptsmithy/ColorMetr/releases/latest) and run it. There is nothing to install.

- **SmartScreen may warn**, because the app is not code signed. Choose *More info*, then *Run anyway*.
- **When the firewall asks**, allow ColorMetr on private networks, so the phone can reach it.

To update, press *Check for updates* in the main window. ColorMetr never checks by itself, and it installs
an update only when you press *Update*.

### iPhone (iOS 16 or later)

ColorMetr is not in the App Store. With [SideStore](https://sidestore.io):

1. Open **Sources** and tap **+**.
2. Add this address:

   ```
   https://raw.githubusercontent.com/promptsmithy/ColorMetr/main/sidestore.json
   ```

3. Install ColorMetr from the new source. New versions show up there as updates.

Or download the unsigned `.ipa` and sign it with your own Apple ID in AltStore, Sideloadly or a similar tool.
With a free Apple ID it must be renewed every 7 days.

## Calibrate

<img src="docs/iphone.png" width="340" align="right" alt="The iPhone app while measuring, and when it is finished">

**Prepare**

- Set the monitor to a neutral picture mode, such as *User* or *Standard*. Turn off extras such as
  vivid colours, dynamic contrast and blue light filters.
- Turn off HDR, Night light, automatic brightness and *Automatically manage color for apps*.
- Let the monitor warm up, and dim the room.

**Measure**

1. Choose the monitor, then *Calibrate this monitor*.
2. Scan the code with ColorMetr on the phone. Both must be on the same Wi-Fi.
3. Rest the phone 25 to 35 cm from the screen, facing the circles, and press *Start*.
4. Leave it there until it plays a sound.

A blurry camera picture that pauses now and then is normal. If the phone is knocked, ColorMetr takes
that reading again. Only after a real move does it start the current part again. Esc cancels at any time and
brings back the previous state.

**See the difference**

Choose *Compare* to see any two calibrations, or none, side by side. Look along the middle: when
the whole screen changes at once, your eyes adapt within seconds.

> [!IMPORTANT]
> A calibration only fits the monitor settings it was made with. Calibrate again after
> changing the picture mode, contrast or colour temperature.

<br clear="right">

### Settings for each monitor

Under *Settings*, choose the *Colours* you want. A change counts from the next calibration.

| Colours | For |
|---|---|
| **sRGB** (recommended) | Nearly all websites, apps, games and videos |
| **Mac colours (P3)** | Editing Display P3 photos and videos. Apps that do not manage colours look too vivid. Only offered if the monitor says it shows at least 90% of P3 |
| **Monitor's own** | Leaving strong colours as they are |

The last five calibrations of each monitor are kept under *Saved calibrations*.

### Keep corrections on

Windows forgets a correction after a restart, and games or drivers can reset it. With *Keep corrections on*,
a small helper near the clock puts it back. While the ColorMetr window is closed, right-click the helper to switch
between saved calibrations.

> [!NOTE]
> **Before deleting ColorMetr**, turn *Colour correction* off for each monitor, turn *Keep corrections on* off,
> and close the window. The colour profile otherwise stays active.

## Several monitors

Calibrate them one at a time, with the same *Colours* setting, to make them look alike. Then use
**Match brightness** and point the phone at each monitor when asked.

<img src="docs/brightness.png" width="560" alt="Two monitors before and after matching their brightness">

- *Brighten the dimmer one* turns it up as far as it goes, so nothing gets darker. *Dim the brighter one* turns that down instead.
- ColorMetr changes the monitor's own setting through the display cable (DDC/CI). *Restore old brightness* undoes it.
- If a monitor does not allow that, a live reading guides you while you use its buttons. You can also
  dim the picture in software, which costs some contrast.

Different kinds of panels never match completely. On TN monitors, colours and dark tones also change with the viewing angle.

## Questions

**Can I calibrate a monitor without a colorimeter?**
Yes, for everyday use. ColorMetr removes colour casts and corrects gamma with the iPhone's camera. For print or
professional photo and video work, a hardware colorimeter is still the right tool.

**How do I make two monitors look the same?**
Calibrate each one with the same *Colours* setting, then use *Match brightness*. See
[Several monitors](#several-monitors). Different kinds of panels get closer, but never match completely.

**Does it work with an Android phone, or on a Mac?**
No. It needs a Windows 10 or 11 PC and an iPhone with iOS 16 or later.

**Is it free?**
Yes, and open source under the GNU GPL, version 3. There are no accounts, ads or tracking.

## Problems

Press **Report a problem** under *Help and logs* on the PC. It saves the logs of both apps in one file and opens a new
GitHub issue, where you describe what happened and add the file. ColorMetr uploads nothing itself. Issues are public.

<details>
<summary><b>The phone cannot connect</b></summary>

- Both devices must be on the same Wi-Fi, not a guest network.
- Allow ColorMetr in the Windows firewall on private networks.
- On the iPhone, allow *Local Network* and *Camera* for ColorMetr in the system settings.

</details>

<details>
<summary><b>A monitor does not change its brightness</b></summary>

Turn on *DDC/CI* in the monitor's own menu, if it has that. Some picture modes, often the sRGB mode, lock the brightness. Choose
another mode and calibrate again.

</details>

<details>
<summary><b>Colours look less vivid than before</b></summary>

Many monitors show stronger colours than sRGB, and ColorMetr tones them down. To keep them, choose *Monitor's own* or
*Mac colours (P3)* under *Settings* and calibrate again.

</details>

<details>
<summary><b>Where the logs are, and what is in them</b></summary>

After every calibration or matching, the phone passes its log to the PC over their own connection. Logs contain
device and display models, system versions, readings and errors. They do not contain pairing codes, pictures, full network
addresses or names.

- **Windows:** *Copy log* copies both. They are also in `%APPDATA%\ColorMetr`, as `ColorMetr-log.txt` and
  `ColorMetr-log-iPhone.txt`.
- **iPhone:** *Share log*, or Files > On My iPhone > ColorMetr. Needed when the phone cannot connect to the PC.

**Send log** is for someone who helps you directly. It sends both logs, encrypted on the PC, through
[ntfy.sh](https://ntfy.sh), a public message relay that deletes them after about 12 hours. Your helper needs your *log
code*: copy it once in the Windows app and give it only to them. If the window does not open, run
`ColorMetr.exe --send-log`. The log code is in `%APPDATA%\ColorMetr\log-code.txt`.

To read sent logs, run this and paste the log code:

```
cargo run -p colormetr-core --example fetch_log
```

</details>

## How it works

The phone locks focus and exposure and reads unprocessed RAW sensor data. Greys are split into the monitor's own
measured red, green and blue, so correcting them does not depend on the camera's colour accuracy.
The white point does: it uses the colour matrix in the phone's RAW metadata, so it is an estimate.

The PC applies the correction as a table for each colour in the graphics card. On Windows 11 it can also mix the colours, through
a colour profile, to tone strong ones down. The phone checks that this worked, and otherwise the profile is removed again.
The strength of red, green and blue is measured to about 10%, and weak colours cannot be made stronger.

The code on the screen contains a one-time key. The two apps talk directly over the local network, encrypted with the
[Noise protocol](https://noiseprotocol.org). Only *Send log*, *Check for updates* and *Report a problem* use the internet.

<details>
<summary><b>More about the colour profile</b></summary>

Each calibration gives Windows 11 a colour profile, so apps such as Photoshop know what the corrected
display looks like. A display that measures close to sRGB is called sRGB, because the camera is not good enough to tell them apart. The
profile does not contain the correction itself, so it is of no use on another PC. It stays active until you
turn *Colour correction* off, which puts the old profile back.

</details>

## Built with AI

ColorMetr was built using AI: the code, tests and texts were written with
[Claude Code](https://claude.com/claude-code), and the results were tested on real monitors and a real iPhone.

## Build it yourself

Everything is written in Rust.

| Folder | Contents |
|---|---|
| `crates/core` | Calibration maths, encrypted link, measurement session |
| `crates/desktop` | Windows app, with egui |
| `crates/ios` | iPhone app, with UIKit and AVFoundation called from Rust |

```
cargo test --workspace
scripts/build-exe.sh        # Windows EXE; needs mingw-w64 and the x86_64-pc-windows-gnu target
scripts/build-ipa.sh        # unsigned IPA; needs Xcode and the aarch64-apple-ios target
scripts/build-ipa.sh sim    # iOS Simulator build with a simulated camera
scripts/sidestore.py "What is new"   # adds the built IPA to sidestore.json
```

`ColorMetr.exe --demo` shows the whole process with a simulated phone and changes nothing.

No signing material belongs in this repository, and `.gitignore` blocks the usual file types. Change
`CFBundleIdentifier` in `packaging/Info.plist` when signing with your own account.

## Licence

Copyright (C) 2026 The ColorMetr authors

ColorMetr is free software under the [GNU GPL, version 3](LICENSE). You may use, change and share it.
If you share a changed version, you must share its source code under the same licence and credit
ColorMetr by Promptsmithy, as [NOTICE](NOTICE) says. It comes with no warranty.

The libraries it is built with have their own licences, see
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt).
