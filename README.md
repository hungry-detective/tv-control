# TV Control

Watch and control your **Android TV** from a **Windows** PC, and show your PC on the TV.
One portable folder: no install, no Python, no account.

- **TV → Laptop**: the TV's screen in a window, with a remote-control panel (Home, Back, arrows, volume, channels, numbers, inputs, apps with their real icons).
- **Laptop → TV**: your PC screen and sound on the TV (H.264, low delay).
- **Files**: browse the TV's storage like File Explorer, copy both ways, drag and drop, play a video on the TV.
- **Screen off**: darken the TV and mute it while you keep watching on the PC.
- **Phone remote**: open a link on your phone (same Wi-Fi) and use it as a remote.

Works with Android TV, Google TV and Fire TV (Android 7+), Windows 10/11 64-bit.

## Get started

1. Download `TV-Control-windows-x64.zip` from [Releases](../../releases) and unzip it anywhere.
2. On the TV, turn on network debugging:
   *Settings → Device Preferences → About* → press **Build** 7 times, then
   *Developer options* → **Network debugging** (on some TVs **USB debugging** + **ADB over network**, or **Wireless debugging**).
3. Start **TV Control.exe**. It searches your Wi-Fi for the TV, or type the TV's IP address
   (*Settings → Network* on the TV) and press **Connect**.
4. The TV asks **"Allow debugging?"**: tick **Always allow** and choose **Allow**.

The first time, TV Control installs its small helper app on the TV (for showing your PC on the TV and for app icons).
If Windows Firewall asks, allow TV Control on private networks (needed for the phone remote and for sound on the TV).

## Notes

- Live TV / HDMI inputs and protected video (YouTube, Netflix…) show **black** in the TV window: TVs draw them on a hardware layer that cannot be captured. They still play normally on the TV.
- Remote keys are instant on TVs that allow it, otherwise they go through Android's `input keyevent` (a little slower).
- Everything stays on your network; nothing is sent anywhere else.

## Folder

| | |
|---|---|
| `TV Control.exe` | the PC app (Rust, egui) |
| `tv-mirror.apk` | helper app for the TV (installed automatically) |
| `scrcpy\` | [scrcpy](https://github.com/Genymobile/scrcpy) 5.0.1 and adb |
| `data\` | made on first run: settings, app icons, log |

## Build from source

- PC app (needs [Rust](https://rustup.rs)): `powershell -ExecutionPolicy Bypass -File source\build-pc-app.ps1`
- TV app (needs JDK 17+ and the Android SDK): `powershell -ExecutionPolicy Bypass -File source\build-tv-app.ps1`
- Put scrcpy 5.0.1 for Windows x64 in a `scrcpy\` folder next to the exe.

## License

MIT. scrcpy and adb are under the Apache License 2.0 (see `scrcpy\LICENSE.txt` in the release).
