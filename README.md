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
| Motherboard fans | ITE IT8613E, IT8620E, IT8628E, IT8686E, IT8688E, IT8689E, IT8696E, IT8721F, IT8728F, IT8772E | PawnIO LPC module |
| | Nuvoton NCT6791D–NCT6799D (most ASUS, ASRock), NCT6683D, NCT6686D, NCT6687D (most MSI) | PawnIO LPC module |
| Graphics card fans | NVIDIA GeForce | NVML |
| | AMD Radeon | ADL |
| | Intel Arc | Intel Graphics Control Library |

Everything except ITE, AMD and Intel CPUs, and NVIDIA cards is untested on real hardware so far; reports are welcome. Each part is detected at start; what is missing is skipped and reported, and the rest keeps working.

Not supported yet: MSI 800-series boards (NCT6687DR), second ITE chips behind a Gigabyte embedded controller, Fintek chips, and USB fan hubs. AMD cards that only accept fan curves (some RX 7000 and 9000 models) stay under the driver's control.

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

- `src/hw/ite.rs`, `src/hw/nct.rs`, `src/hw/ec.rs`, `src/hw/adl.rs` and `src/hw/amd.rs` use register tables and structures from [LibreHardwareMonitor](https://github.com/LibreHardwareMonitor/LibreHardwareMonitor) and are under the [MPL 2.0](https://www.mozilla.org/MPL/2.0/).
- The signed PawnIO modules in `modules` are under the LGPL 2.1, see [modules/COPYING](modules/COPYING).
