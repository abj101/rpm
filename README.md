# rpm

A fan controller for Windows that measures how loud each fan is and how well it cools, then builds quiet fan curves you can edit.

![The My Rig tab of rpm](assets/screenshot.png)

## Features

- **Optimize:** runs the fans under load for about 10 minutes, listens through a microphone, and fits curves to the measurements.
- **Fan curves:** drag points, double-click to add, right-click to remove.
- **My Rig:** a 3D view of the case with each fan in place.
- **Noise and Compare:** live loudness, and the noise and temperatures to expect from each profile.

rpm runs from the tray. Audio is never stored, and there is no account or telemetry.

## Hardware support

rpm reads sensors and drives fans through [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor), the library behind most open-source fan tools, so it supports what that library supports:

| Part | Supported |
| --- | --- |
| CPU temperature and power | AMD Ryzen and older AMD, Intel Core |
| Motherboard fans | Super I/O chips from ITE, Nuvoton (including MSI's NCT6687D), Fintek and Winbond, about 60 models; board-specific fan names for many ASUS, ASRock, Gigabyte and MSI boards |
| Graphics card fans | NVIDIA GeForce (NVAPI, old and new cards), AMD Radeon (ADL) |
| USB controllers | NZXT Kraken, Aquacomputer, ARCTIC, Razer, MSI AIO and a few more |

Each part is detected at start; what is missing is reported, and the rest keeps working. Intel Arc cards report their temperature but their fans cannot be set, and AMD cards that only accept fan curves (some RX 7000 and 9000 models) stay under the driver: LibreHardwareMonitor does not control those yet.

> [!WARNING]
> rpm writes to real hardware. A separate process hands every fan back to the firmware when rpm exits, crashes or hangs. Use it at your own risk, and close other fan control software first.

## Requirements

- Windows 11, run as administrator
- The [PawnIO](https://pawnio.eu) driver, for CPU and motherboard sensors. It is the signed kernel driver that replaced WinRing0, which Microsoft Defender flags as vulnerable. Graphics cards and USB controllers work without it.

## Build

Needs Rust and the [.NET SDK](https://dotnet.microsoft.com/download); the hardware process targets .NET Framework 4.7.2, which ships with Windows.

```powershell
cargo build --release
.\target\release\rpm.exe
```

The build puts `rpm-hw\` next to `rpm.exe`; keep them together. On first start rpm detects the fans and asks where each one is. To try it without hardware access, run `rpm.exe --sim`.

## License

MIT, see [LICENSE](LICENSE). LibreHardwareMonitor is under the [MPL 2.0](https://www.mozilla.org/MPL/2.0/) and is used unmodified.
