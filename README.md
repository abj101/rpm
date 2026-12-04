# rpm

A small fan controller for Windows 11. It measures how loud each fan is and how well it cools, then writes quiet fan curves that you can edit.

![The My Rig tab of rpm](assets/screenshot.png)

## What it does

- **Optimize:** runs your fans under load for about 20 minutes, listens with your microphone, and makes curves from what it measured.
- **Fan curve:** drag points, double-click to add one, right-click to remove one.
- **My Rig:** shows your PC in 3D, with each fan where it really is.
- **Noise:** shows how loud the PC is right now.
- **Compare:** shows the noise and temperatures to expect from each profile.

rpm stays in the tray when you close its window. Sound is never saved, and rpm has no account and no telemetry.

## What you need

- Windows 11 and administrator rights
- The [PawnIO](https://pawnio.eu) driver
- A motherboard with the ITE IT8689E fan chip
- An NVIDIA graphics card, if rpm should control its fans too

So far rpm has only been tested on one PC: a Gigabyte B650 GAMING X AX with a Ryzen 5 7600 and an RTX 4060. On other boards the fan names may be wrong, or rpm may not find the fans.

> [!WARNING]
> rpm controls real hardware. It has safety limits and gives the fans back to the BIOS when it quits or crashes, but use it at your own risk. Close other fan control programs first.

## Build and run

Install [Rust](https://rustup.rs), then:

```powershell
cargo build --release
.\target\release\rpm.exe
```

On the first start, rpm finds your fans and asks where each one is.

To try it without touching any hardware, run it on a simulated PC:

```powershell
.\target\release\rpm.exe --sim
```

## Licence

MIT, see [LICENSE](LICENSE), with two exceptions:

- `src/hw/ite.rs` and `src/hw/amd.rs` use register tables from [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor) and are under the [MPL 2.0](https://www.mozilla.org/MPL/2.0/).
- The PawnIO modules in `modules` are under the LGPL 2.1, see [modules/COPYING](modules/COPYING).
