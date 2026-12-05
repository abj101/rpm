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

| Part | Supported | How |
| --- | --- | --- |
| CPU temperature and power | AMD Ryzen (Zen 1–5), Intel Core | PawnIO MSR / SMN modules |
| Motherboard fans | ITE IT8613E, IT8620E, IT8628E, IT8686E, IT8688E, IT8689E, IT8696E, IT8721F, IT8728F, IT8772E; Nuvoton NCT6791D, NCT6792D, NCT6793D, NCT6795D, NCT6796D, NCT6797D, NCT6798D, NCT6799D (untested) | PawnIO LPC module |
| Graphics card fans | NVIDIA GeForce | NVML, from the driver |

Parts that are not supported are skipped and reported; the rest keeps working. MSI boards with the Nuvoton NCT6687D, boards with Fintek chips, and AMD or Intel graphics cards are not supported yet. Contributions are welcome.

> [!WARNING]
> rpm writes to real hardware. It verifies every write and hands each fan back to the firmware on exit or crash, through a separate watchdog process. Use it at your own risk, and close other fan control software first.

## Requirements

- Windows 11, run as administrator
- The [PawnIO](https://pawnio.eu) driver

## Build

```powershell
cargo build --release
.\target\release\rpm.exe
```

On first start rpm detects the fans and asks where each one is. To try it without hardware access, run `rpm.exe --sim`.

## License

MIT, see [LICENSE](LICENSE), except:

- `src/hw/ite.rs`, `src/hw/nct.rs` and `src/hw/amd.rs` use register tables from [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor) and are under the [MPL 2.0](https://www.mozilla.org/MPL/2.0/).
- The signed PawnIO modules in `modules` are under the LGPL 2.1, see [modules/COPYING](modules/COPYING).
