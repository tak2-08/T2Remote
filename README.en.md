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
- **Second monitor:** use the tablet as an extra screen
- Zoom, monitor switching, start and stop from the notification area

Not yet: sound, clipboard sync, file transfer.

## Requirements

- 64-bit Windows 10 or 11
- A graphics card with a hardware H.264 encoder. **Tested only on an NVIDIA RTX 3070.**
- Tablet browser: connecting was verified with Safari on iPad and iPhone. Android is untested.

## Install and run

1. Download the zip from [Releases](https://github.com/tak2-08/T2Remote/releases/latest) and unpack it, keeping the folder layout.
2. Run `T2Remote.exe`. The binary is not code-signed: if "Windows protected your PC" appears, choose **More info → Run anyway**.
3. In the firewall prompt, allow **private networks** only.
4. Scan the QR code shown on the PC (or open `http://PC-IP:8480`), then enter the 6-digit PIN.

## Second monitor

Verified with an iPad (NVIDIA RTX 3070, Windows 11). This installs a virtual display driver.

It uses [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) 26.12.3 (MIT, signed). Press **서브 모니터 → 설치** in the PC window: the official release is downloaded, checked by hash and signature, and installed with administrator approval. If a monitor stays black, run `driver\uninstall-vdd.ps1` as administrator from Safe Mode.

## Security

- Private (LAN) addresses only. Do not forward the ports to the internet.
- **The default connection is plain HTTP: use it only on a network you trust.** WebRTC encrypts the picture and input, but the connection setup is not encrypted, so someone who can intercept and alter traffic on your network could control the PC.
- HTTPS is optional: follow `http://PC-IP:8480/setup` to install the certificate made by your PC (restricted to private addresses and `.local`), then use `https://PC-IP:8443`.
- Pairing uses the PIN on the PC (locked for a minute after 5 wrong tries). The device key is sent once, at pairing; later connections answer a challenge.
- On a PC shared by several signed-in Windows accounts, another account can open the PIN page on `127.0.0.1`.

## Build

Install Rust and the Visual Studio C++ build tools, then `cargo build --release`. `scripts\package.ps1` makes the release zip.

## License

[MIT](LICENSE). Licenses of bundled libraries: [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt). Patent terms for the H.264 codec are separate from this license.
