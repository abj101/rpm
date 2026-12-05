// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at http://mozilla.org/MPL/2.0/.
// Register layout and write sequence from LibreHardwareMonitor (Nct677X.cs, LpcIO.cs).
// Copyright (C) LibreHardwareMonitor and Contributors.
// Partial Copyright (C) Michael Möller <mmoeller@openhardwaremonitor.org> and Contributors.

//! Nuvoton NCT6683D, NCT6686D and NCT6687D, found on most MSI boards. They are run by firmware of their own and are
//! reached through pages of registers, not banks. Not yet tried on real hardware.

use super::{Fan, Mode, Res, Snapshot, Temp, pawnio::*};
use std::{
    thread::sleep,
    time::{Duration, Instant},
};

const PAGE: u16 = 4;
const INDEX: u16 = 5;
const DATA: u16 = 6;
/// Written to the page register when nobody is using it.
const FREE: u8 = 0xFF;

const FANS: usize = 8;
const RPM: u16 = 0x140;
const OUT: u16 = 0x160;
const COMMAND: u16 = 0xA28;
/// One bit per fan: set is a fixed duty, clear is the firmware's curve.
const MODE: u16 = 0xA00;
const REQUEST: u16 = 0xA01;
const REQUEST_START: u8 = 0x80;
const REQUEST_DONE: u8 = 0x40;
/// The firmware needs this long to take a request.
const SETTLE: Duration = Duration::from_millis(50);
const TEMP: u16 = 0x100;
const TEMPS: usize = 7;

const NAMES: [&str; FANS] =
    ["CPU Fan", "Pump Fan", "System Fan 1", "System Fan 2", "System Fan 3", "System Fan 4", "System Fan 5", "System Fan 6"];

/// Chip id and revision at port 0x2E.
const CHIPS: [u16; 4] = [0xC732, 0xD440, 0xD441, 0xD592];
const NCT6687D: u16 = 0xD592;
/// MSI's 800-series boards carry an NCT6687DR with the same id, which needs a different write sequence.
const DR_BOARDS: [&str; 5] = ["B840", "B850", "B860", "X870", "Z890"];

/// Single register access, page << 8 | index. Lets the write logic run against a fake chip in tests.
trait Regs {
    fn get(&self, r: u16) -> Option<u8>;
    fn put(&self, r: u16, v: u8) -> Option<()>;
}

/// What the firmware had programmed for one channel. Only `save` and `parse` make one, and both
/// insist that the firmware was in charge, so restoring it always hands control back.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    channel: usize,
    command: u8,
}

impl Saved {
    pub fn channel(&self) -> usize {
        self.channel
    }

    pub fn to_text(&self) -> String {
        format!("{} {}", self.channel, self.command)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let n: Vec<u8> = text.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let [channel, command] = n[..] else { return None };
        ((channel as usize) < FANS).then_some(Self { channel: channel as usize, command })
    }
}

fn save(chip: &impl Regs, channel: usize) -> Res<Saved> {
    let get = |r| chip.get(r).ok_or("fan chip did not answer");
    if get(MODE)? & 1 << channel != 0 {
        return Err("the motherboard is not in charge of this fan; another program left it in manual mode".into());
    }
    Ok(Saved { channel, command: get(COMMAND + channel as u16)? })
}

/// Same order as LibreHardwareMonitor: ask, set the mode bit and the duty, then tell the firmware it is done.
fn set(chip: &impl Regs, channel: usize, percent: f32, wait: impl Fn()) -> Res<()> {
    if !(0.0..=100.0).contains(&percent) {
        return Err(format!("bad duty {percent}"));
    }
    let duty = super::ite::duty_byte(percent);
    let bit = 1 << channel;
    let write = || {
        chip.put(REQUEST, REQUEST_START)?;
        wait();
        chip.put(MODE, chip.get(MODE)? | bit)?;
        chip.put(COMMAND + channel as u16, duty)?;
        chip.put(REQUEST, REQUEST_DONE)?;
        wait();
        (chip.get(MODE)? & bit != 0 && chip.get(COMMAND + channel as u16)? == duty).then_some(())
    };
    write().ok_or_else(|| "fan chip did not accept the new duty".into())
}

fn restore(chip: &impl Regs, s: &Saved, wait: impl Fn()) -> Res<()> {
    let bit = 1 << s.channel;
    let write = || {
        chip.put(MODE, chip.get(MODE)? & !bit)?;
        chip.put(REQUEST, REQUEST_START)?;
        wait();
        chip.put(COMMAND + s.channel as u16, s.command)?;
        chip.put(REQUEST, REQUEST_DONE)?;
        wait();
        (chip.get(MODE)? & bit == 0).then_some(())
    };
    write().ok_or_else(|| "fan chip did not accept the restore".into())
}

pub struct Ec {
    io: Module,
    bus: BusLock,
    base: u16,
}

impl Ec {
    pub fn open() -> Res<Self> {
        let io = Module::load(include_bytes!("../../modules/LpcIO.bin"))?;
        let bus = BusLock::new(ISA)?;
        let base = {
            let _g = bus.lock()?;
            io.call::<0>("ioctl_select_slot", &[0])?;
            // Enter configuration mode, look up the base address, and always leave again.
            let found = outb(&io, 0x2E, 0x87).and_then(|()| outb(&io, 0x2E, 0x87)).and_then(|()| find_base(&io));
            outb(&io, 0x2E, 0xAA)?;
            found?
        };
        let ec = Self { io, bus, base };
        {
            let _g = ec.bus.lock()?;
            // Starts the monitoring and maps the sensors, as LibreHardwareMonitor does on every start.
            let init = || {
                let r = ec.get(0x180)?;
                if r & 0x80 == 0 {
                    ec.put(0x180, r | 0x80)?;
                }
                (0x61..=0x65).try_for_each(|v| ec.put(0x1BB + (v - 0x61) as u16, v))
            };
            init().ok_or("fan chip does not answer as expected")?;
        }
        Ok(ec)
    }

    pub fn save(&self, channel: usize) -> Res<Saved> {
        let _g = self.bus.lock()?;
        save(self, check(channel)?)
    }

    pub fn set(&self, channel: usize, percent: f32) -> Res<()> {
        let _g = self.bus.lock()?;
        set(self, check(channel)?, percent, || sleep(SETTLE))
    }

    pub fn restore(&self, s: &Saved) -> Res<()> {
        let _g = self.bus.lock()?;
        restore(self, s, || sleep(SETTLE))
    }

    pub fn read(&self, s: &mut Snapshot) {
        let guard = self.bus.lock();
        let reg = |r| if guard.is_ok() { self.get(r) } else { None };
        for i in 0..TEMPS {
            let r = TEMP + 2 * i as u16;
            let celsius = reg(r).zip(reg(r + 1)).map(|(t, half)| t as i8 as f32 + 0.5 * (half >> 7) as f32);
            s.temps.push(Temp {
                id: format!("ec/temp{i}"),
                name: format!("Board {}", i + 1),
                celsius: celsius.filter(|t| (1.0..=125.0).contains(t)),
            });
        }
        let mode = reg(MODE);
        for i in 0..FANS {
            let r = RPM + 2 * i as u16;
            let fan_mode = match mode {
                None => Mode::Unknown,
                Some(m) if m & 1 << i != 0 => Mode::Software,
                Some(_) => Mode::Firmware,
            };
            s.fans.push(Fan {
                id: format!("ec/{i}"),
                name: NAMES[i].into(),
                rpm: reg(r).zip(reg(r + 1)).map(|(hi, lo)| u16::from_be_bytes([hi, lo]) as f32),
                mode: fan_mode,
                duty: if fan_mode == Mode::Software { reg(OUT + i as u16).map(|d| d as f32 / 2.55) } else { None },
            });
        }
    }

    /// Waits up to half a second for another program to finish, then takes the page register anyway.
    fn select(&self, r: u16) -> Option<()> {
        let start = Instant::now();
        while inb(&self.io, self.base + PAGE).ok()? != FREE {
            if start.elapsed() > Duration::from_millis(500) {
                outb(&self.io, self.base + PAGE, FREE).ok()?;
                break;
            }
            sleep(Duration::from_millis(1));
        }
        outb(&self.io, self.base + PAGE, (r >> 8) as u8).ok()?;
        outb(&self.io, self.base + INDEX, r as u8).ok()
    }
}

/// Hold the bus lock for all of these.
impl Regs for Ec {
    fn get(&self, r: u16) -> Option<u8> {
        self.select(r)?;
        let v = inb(&self.io, self.base + DATA).ok();
        outb(&self.io, self.base + PAGE, FREE).ok()?;
        v
    }

    fn put(&self, r: u16, v: u8) -> Option<()> {
        self.select(r)?;
        let done = outb(&self.io, self.base + DATA, v).ok();
        outb(&self.io, self.base + PAGE, FREE).ok()?;
        done
    }
}

fn check(channel: usize) -> Res<usize> {
    if channel < FANS { Ok(channel) } else { Err(format!("this chip has no fan {channel}")) }
}

fn find_base(io: &Module) -> Res<u16> {
    let word = |r: u64| io.call::<1>("ioctl_superio_inw", &[r]).map(|v| v[0] as u16);
    let id = word(0x20)?;
    if !CHIPS.contains(&id) {
        return Err(format!("unsupported Super I/O chip {id:04X}"));
    }
    if id == NCT6687D && is_dr_board() {
        return Err("the NCT6687DR of MSI's 800-series boards is not supported yet".into());
    }
    // Also tells the module which ports it may touch from now on.
    io.call::<0>("ioctl_find_bars", &[])?;
    // Logical device 0x0B is the hardware monitor.
    io.call::<0>("ioctl_superio_outb", &[0x07, 0x0B])?;
    let (a, b) = (word(0x60)?, word(0x60)?);
    if a != b || a < 0x100 || a & 0xF007 != 0 {
        return Err(format!("bad sensor base address {a:04X}/{b:04X}"));
    }
    Ok(a)
}

/// From the board's SMBIOS name, which Windows keeps in the registry. Unknown counts as such a board: refusing is safe.
fn is_dr_board() -> bool {
    let read = |name| super::bios(name);
    match (read("BaseBoardManufacturer"), read("BaseBoardProduct")) {
        (Some(maker), Some(product)) => dr(&maker, &product),
        _ => true,
    }
}

fn dr(maker: &str, product: &str) -> bool {
    let product = product.to_uppercase();
    maker.to_uppercase().contains("MICRO-STAR") && DR_BOARDS.iter().any(|b| product.contains(b))
}

fn inb(io: &Module, port: u16) -> Res<u8> {
    io.call::<1>("ioctl_pio_inb", &[port as u64]).map(|v| v[0] as u8)
}

fn outb(io: &Module, port: u16, v: u8) -> Res<()> {
    io.call::<0>("ioctl_pio_outb", &[port as u64, v as u64]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::BTreeMap};

    /// Only the registers the tests set up exist; any other access fails like a chip that does not answer.
    struct Fake(RefCell<BTreeMap<u16, u8>>);

    impl Regs for Fake {
        fn get(&self, r: u16) -> Option<u8> {
            self.0.borrow().get(&r).copied()
        }
        fn put(&self, r: u16, v: u8) -> Option<()> {
            *self.0.borrow_mut().get_mut(&r)? = v;
            Some(())
        }
    }

    fn fake() -> Fake {
        let mut m = BTreeMap::from([(MODE, 0b0100_0000), (REQUEST, 0)]);
        for ch in 0..FANS as u16 {
            m.insert(COMMAND + ch, 0x30 + ch as u8);
        }
        Fake(RefCell::new(m))
    }

    #[test]
    fn set_touches_only_its_channel_and_restore_undoes_it() {
        for ch in [0, 1, 7] {
            let chip = fake();
            let before = chip.0.borrow().clone();
            let saved = save(&chip, ch).unwrap();
            set(&chip, ch, 40.0, || {}).unwrap();
            assert_eq!(chip.get(MODE), Some(0b0100_0000 | 1 << ch));
            assert_eq!(chip.get(COMMAND + ch as u16), Some(102));
            assert_eq!(chip.get(REQUEST), Some(REQUEST_DONE));
            restore(&chip, &Saved::parse(&saved.to_text()).unwrap(), || {}).unwrap();
            let mut want = before;
            want.insert(REQUEST, REQUEST_DONE);
            assert_eq!(*chip.0.borrow(), want);
        }
    }

    #[test]
    fn refuses_unsafe_states() {
        let chip = fake();
        assert!(save(&chip, 6).is_err(), "manual mode must never be saved as the firmware setting");
        assert_eq!(Saved::parse("8 80"), None);
        assert_eq!(Saved::parse("3"), None);
        for bad in [-1.0, 100.5, f32::NAN] {
            assert!(set(&chip, 3, bad, || {}).is_err());
        }
        chip.0.borrow_mut().remove(&(COMMAND + 2));
        assert!(set(&chip, 2, 60.0, || {}).is_err());
    }

    #[test]
    fn knows_the_dr_boards() {
        assert!(dr("Micro-Star International Co., Ltd.", "MAG X870 TOMAHAWK WIFI (MS-7E51)"));
        assert!(!dr("Micro-Star International Co., Ltd.", "MAG B650 TOMAHAWK WIFI (MS-7D75)"));
        assert!(!dr("Gigabyte Technology Co., Ltd.", "X870 AORUS ELITE"));
    }
}
