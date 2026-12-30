# T2Remote

View and control a Windows PC from an **iPad, tablet or phone** on the same network. Nothing to install on the tablet: it connects with the browser.

[한국어](README.md) · [Download the latest release](https://github.com/tak2-08/T2Remote/releases/latest)

The user interface is currently **Korean only**.

![T2Remote on a tablet](docs/tablet.jpg)

*The PC desktop shown is an illustration. Wallpaper photo: [Philip Oroni](https://unsplash.com/@philipsfuture), [Unsplash License](https://unsplash.com/license).*

## Features

- **Laptop layout:** a large touch screen on top, a trackpad in the middle below it (buttons above the pad), widgets on both sides
- **Optional widgets:** CPU/GPU/RAM, clock, media and volume, shortcuts
- **Keyboard:** opens by itself when you tap a text field on the PC; optional shortcut row
- **Game mode:** a game pad below the picture, seen by the PC as an Xbox controller or as keyboard and mouse
- **Second monitor:** use the tablet as an extra screen
- **Sound:** hear the PC on the tablet
- **Clipboard:** text copied on the PC is offered to the tablet
- **Files:** download from and upload to shared folders
- Zoom, monitor switching, start and stop from the notification area

Text copied on the tablet is not sent to the PC automatically; paste it through the keyboard.

## Requirements

- 64-bit Windows 10 or 11
- A graphics card with a hardware H.264 encoder. **Tested only on an NVIDIA RTX 3070.**
- Tablet browser: connecting was verified with Safari on iPad and iPhone. Android is untested.

## Install and run

1. Download the zip from [Releases](https://github.com/tak2-08/T2Remote/releases/latest) and unpack it, keeping the folder layout.
2. Run `T2Remote.exe`. The binary is not code-signed: if "Windows protected your PC" appears, choose **More info → Run anyway**.
3. In the firewall prompt, allow **private networks** only.
4. Scan the QR code shown on the PC (or open `http://PC-IP:8480`), then enter the 6-digit PIN.

## Game mode

When a game comes to the front, the tablet shows the PC picture as large as possible with a game pad below it (translucent over the picture where there is no room). **게임** in the menu turns it on and off by hand.

- **Xbox pad:** Windows sees an Xbox 360 controller. Needs the [ViGEmBus](https://github.com/nefarius/ViGEmBus) 1.22.0 driver (BSD-3-Clause, no longer developed since 2023): press **게임 패드 → 설치** in the PC window; the official release is checked by hash and signature. Remove it from Windows' list of installed apps.
- **Keyboard and mouse:** no driver; real key presses and relative mouse motion. Keys can be changed per game.
- While a game hides the mouse pointer, dragging on the picture turns the camera.
- Windows blocks keyboard and mouse input to games running as administrator, and some anti-cheat systems reject virtual input. Rumble works in Android browsers only.
- **Not yet verified:** tested only with a browser on the PC and a test window, not on a real tablet or with a real game. The driver install and the Xbox pad are untested.

## Sound, clipboard, files

- **Sound:** tap **소리** in the menu. Browsers start muted; after you turn it on, one touch restores it next time. The PC keeps playing too.
- **Clipboard (PC to tablet):** text copied on the PC while connected appears as a notice with a copy button. Content that password managers mark private is skipped; it can be turned off in settings.
- **Files:** tap **파일**. The PC's Downloads folder is shared at first; add or remove folders, or share the whole user folder, in the PC window. Access opens on demand and closes after 10 idle minutes. Uploads never overwrite.
- AppData, hidden files and T2Remote's key folder (and dot folders such as `.ssh` in the user folder) are never shown.

## Second monitor
Verified with an iPad (NVIDIA RTX 3070, Windows 11). This installs a virtual display driver.

It uses [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) 26.12.3 (MIT, signed). Press **서브 모니터 → 설치** in the PC window: the official release is downloaded, checked by hash and signature, and installed with administrator approval; its settings folder (`C:\VirtualDisplayDriver`) is then writable by administrators only. If you installed it with 0.1.0, press **다시 설치** once. If a monitor stays black, run `driver\uninstall-vdd.ps1` as administrator from Safe Mode.

## Security

- Private (LAN) addresses only. Do not forward the ports to the internet.
- **The default connection is plain HTTP: use it only on a network you trust.** WebRTC encrypts the picture and input, but the connection setup is not encrypted, so someone who can intercept and alter traffic on your network could control the PC.
- HTTPS is optional: follow `http://PC-IP:8480/setup` to install the certificate made by your PC (restricted to private addresses and `.local`), then use `https://PC-IP:8443`.
- Pairing uses the PIN on the PC. Five wrong tries lock pairing, for one minute at first and twice as long each time after that; the PC shows a notice for new pairings and lockouts. The device key is sent once, at pairing; later connections answer a challenge.
- Every file request is signed, so a captured address cannot be used for other files or to upload. File contents are still unencrypted over plain HTTP.
- A paired device can control the PC, including these sharing settings. Pair only devices you trust.
- The PC page that shows the PIN needs a secret only this Windows account can read; open it from the tray icon.

## Build

Install Rust and the Visual Studio C++ build tools, then `cargo build --release`. `scripts\package.ps1` makes the release zip.

## License

[MIT](LICENSE). Licenses of bundled libraries: [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). Patent terms for the H.264 codec are separate from this license.
