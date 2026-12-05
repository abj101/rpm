// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at http://mozilla.org/MPL/2.0/.
// Register layout from LibreHardwareMonitor (IT87XX.cs, LpcIO.cs, SuperIOHardware.cs).
// Copyright (C) LibreHardwareMonitor and Contributors.
// Partial Copyright (C) Michael Möller <mmoeller@openhardwaremonitor.org> and Contributors.

//! ITE Super I/O chips with 8-bit duty registers, found on most Gigabyte and many ASRock and Biostar boards.

use super::{Fan, Mode, Res, Snapshot, Temp, pawnio::*};

const CONTROL: [u8; 6] = [0x15, 0x16, 0x17, 0x7F, 0xA7, 0xAF];
const DUTY: [u8; 6] = [0x63, 0x6B, 0x73, 0x7B, 0xA3, 0xAB];
const TACH_LOW: [u8; 6] = [0x0D, 0x0E, 0x0F, 0x80, 0x82, 0x4C];
const TACH_HIGH: [u8; 6] = [0x18, 0x19, 0x1A, 0x81, 0x83, 0x4D];
/// Bit in register 0x0C that enables the tachometer. Channels 0-2 are always on.
const TACH_ENABLE: [u8; 6] = [0, 0, 0, 1 << 4, 1 << 5, 1 << 2];

// ponytail: labels are for the B650 GAMING X AX; add a per-board table with the second board.
const FANS: [&str; 6] = ["CPU Fan", "System Fan 1", "System Fan 2", "System Fan 3", "System Fan 4", "CPU Optional"];
const TEMPS: [&str; 6] = ["System", "Chipset", "CPU socket", "PCIe x16", "VRM", "SoC VRM"];

/// Chips at port 0x2E that share the register map above: chip id, fans that can be controlled, temperatures.
/// From LibreHardwareMonitor (IT87XX.cs). Fans past the controls have no duty register and are left out.
const CHIPS: [(u16, usize, usize); 10] = [
    (0x8613, 4, 4),
    (0x8620, 5, 3),
    (0x8628, 6, 6),
    (0x8686, 5, 6),
    (0x8688, 5, 6),
    (0x8689, 6, 6),
    (0x8696, 6, 6),
    (0x8721, 3, 3),
    (0x8728, 3, 3),
    (0x8772, 3, 3),
];
const IT8689E: u16 = 0x8689;

/// Bit per channel 0-2: output is enabled for software control.
const MAIN: u8 = 0x13;
const BANK: u8 = 0x06;
/// Control value for a fixed duty. Bit 7 clear takes the channel away from the firmware.
pub const MANUAL: u8 = 0x7F;

/// Single register access. Lets the write logic run against a fake chip in tests.
trait Regs {
    fn get(&self, r: u8) -> Option<u8>;
    fn put(&self, r: u8, v: u8) -> Option<()>;
}

/// What the firmware had programmed for one channel. Only `save` and `parse` make one, and both
/// insist that the firmware was in charge, so restoring it always hands control back.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    channel: usize,
    control: u8,
    duty: u8,
    main: u8,
}

impl Saved {
    pub fn channel(&self) -> usize {
        self.channel
    }

    pub fn to_text(&self) -> String {
        format!("{} {} {} {}", self.channel, self.control, self.duty, self.main)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let n: Vec<u8> = text.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let [channel, control, duty, main] = n[..] else { return None };
        (channel < 6 && control & 0x80 != 0).then_some(Self { channel: channel as usize, control, duty, main })
    }
}

pub fn duty_byte(percent: f32) -> u8 {
    (percent * 2.55).round() as u8
}

fn save(chip: &impl Regs, channel: usize, banked: bool) -> Res<Saved> {
    bank0(chip, banked)?;
    let get = |r| chip.get(r).ok_or("fan chip did not answer");
    let s = Saved { channel, control: get(CONTROL[channel])?, duty: get(DUTY[channel])?, main: get(MAIN)? };
    if s.control & 0x80 == 0 {
        return Err("the motherboard is not in charge of this fan; another program left it in manual mode".into());
    }
    Ok(s)
}

/// The IT8689E takes the fixed value `MANUAL`; the others keep their low control bits and clear bit 7.
fn set(chip: &impl Regs, channel: usize, percent: f32, it8689e: bool) -> Res<()> {
    if !(0.0..=100.0).contains(&percent) {
        return Err(format!("bad duty {percent}"));
    }
    bank0(chip, it8689e)?;
    let duty = duty_byte(percent);
    let write = || {
        let manual = if it8689e { MANUAL } else { chip.get(CONTROL[channel])? & 0x7F };
        if channel < 3 {
            chip.put(MAIN, chip.get(MAIN)? | 1 << channel)?;
        }
        chip.put(CONTROL[channel], manual)?;
        chip.put(DUTY[channel], duty)?;
        (chip.get(CONTROL[channel])? == manual && chip.get(DUTY[channel])? == duty).then_some(())
    };
    write().ok_or_else(|| "fan chip did not accept the new duty".into())
}

fn restore(chip: &impl Regs, s: &Saved, banked: bool) -> Res<()> {
    bank0(chip, banked)?;
    let write = || {
        chip.put(CONTROL[s.channel], s.control)?;
        if s.channel < 3 {
            let bit = 1 << s.channel;
            chip.put(MAIN, chip.get(MAIN)? & !bit | s.main & bit)?;
        }
        chip.put(DUTY[s.channel], s.duty)?;
        // The duty register may move on its own once the firmware is back in charge.
        (chip.get(CONTROL[s.channel])? == s.control).then_some(())
    };
    write().ok_or_else(|| "fan chip did not accept the restore".into())
}

/// The registers mean something else in the other banks. Only the IT8689E here has banks.
fn bank0(chip: &impl Regs, banked: bool) -> Res<()> {
    if !banked {
        return chip.get(0x00).map(drop).ok_or_else(|| "fan chip did not answer".into());
    }
    match chip.get(BANK) {
        Some(b) if b & 0x60 == 0 => Ok(()),
        _ => Err("fan chip is busy or in an unexpected state".into()),
    }
}

pub struct Ite {
    io: Module,
    bus: BusLock,
    base: u16,
    id: u16,
    fans: usize,
    temps: usize,
}

impl Ite {
    pub fn open() -> Res<Self> {
        let io = Module::load(include_bytes!("../../modules/LpcIO.bin"))?;
        let bus = BusLock::new(ISA)?;
        let base = {
            let _g = bus.lock()?;
            io.call::<0>("ioctl_select_slot", &[0])?;
            // Enter configuration mode, look up the base address, and always leave again.
            let found =
                [0x87, 0x01, 0x55, 0x55].iter().try_for_each(|&b| outb(&io, 0x2E, b)).and_then(|()| find_base(&io));
            outb(&io, 0x2E, 0x02)?;
            outb(&io, 0x2F, 0x02)?;
            found?
        };
        let (id, fans, temps) = base.1;
        let ite = Self { io, bus, base: base.0, id, fans, temps };
        {
            let _g = ite.bus.lock()?;
            if !matches!(ite.get(0x58), Some(0x90 | 0x7F)) || ite.get(0x00).is_none_or(|c| c & 0x10 == 0) {
                return Err(format!("IT{id:04X} does not answer as expected"));
            }
        }
        Ok(ite)
    }

    /// Keeps every other program off the bus. For the watchdog's hardware test.
    pub fn lock(&self) -> Res<Guard<'_>> {
        self.bus.lock()
    }

    pub fn save(&self, channel: usize) -> Res<Saved> {
        let _g = self.bus.lock()?;
        save(self, self.check(channel)?, self.id == IT8689E)
    }

    fn check(&self, channel: usize) -> Res<usize> {
        if channel < self.fans { Ok(channel) } else { Err(format!("this chip has no fan {channel}")) }
    }

    pub fn set(&self, channel: usize, percent: f32) -> Res<()> {
        let _g = self.bus.lock()?;
        set(self, self.check(channel)?, percent, self.id == IT8689E)
    }

    pub fn restore(&self, s: &Saved) -> Res<()> {
        let _g = self.bus.lock()?;
        restore(self, s, self.id == IT8689E)
    }

    /// Raw control and duty registers, to see whether someone else changed them.
    pub fn raw(&self, channel: usize) -> Option<(u8, u8)> {
        let _g = self.bus.lock().ok()?;
        bank0(self, self.id == IT8689E).ok()?;
        Some((self.get(CONTROL[channel])?, self.get(DUTY[channel])?))
    }

    pub fn read(&self, s: &mut Snapshot) {
        let guard = self.bus.lock();
        let ok = guard.is_ok() && bank0(self, self.id == IT8689E).is_ok();
        let reg = |r| if ok { self.get(r) } else { None };

        for i in 0..self.temps {
            s.temps.push(Temp {
                id: format!("ite/temp{i}"),
                name: if self.id == IT8689E { TEMPS[i].into() } else { format!("Board {}", i + 1) },
                celsius: reg(0x29 + i as u8).and_then(temp),
            });
        }
        let enabled = reg(0x0C);
        for i in 0..self.fans {
            let tach_on = enabled.is_some_and(|e| e & TACH_ENABLE[i] == TACH_ENABLE[i]);
            let count = || Some(u16::from_le_bytes([reg(TACH_LOW[i])?, reg(TACH_HIGH[i])?]));
            let mode = match reg(CONTROL[i]) {
                None => Mode::Unknown,
                Some(c) if c & 0x80 != 0 => Mode::Firmware,
                Some(_) => Mode::Software,
            };
            s.fans.push(Fan {
                id: format!("ite/{i}"),
                name: FANS[i].into(),
                rpm: if tach_on { count().and_then(rpm) } else { None },
                mode,
                duty: if mode == Mode::Software { reg(DUTY[i]).map(|d| d as f32 / 2.55) } else { None },
            });
        }
    }
}

/// Hold the bus lock for all of these. `None` when another program moved the address port meanwhile.
impl Regs for Ite {
    fn get(&self, r: u8) -> Option<u8> {
        let (addr, data) = (self.base + 5, self.base + 6);
        outb(&self.io, addr, r).ok()?;
        let v = inb(&self.io, data).ok()?;
        (inb(&self.io, addr).ok()? == r).then_some(v)
    }

    fn put(&self, r: u8, v: u8) -> Option<()> {
        let (addr, data) = (self.base + 5, self.base + 6);
        outb(&self.io, addr, r).ok()?;
        // Checked before writing, so a stray access cannot redirect the write to another register.
        if inb(&self.io, addr).ok()? != r {
            return None;
        }
        outb(&self.io, data, v).ok()
    }
}

/// The sensor base address, and the chip's id, fans and temperatures.
fn find_base(io: &Module) -> Res<(u16, (u16, usize, usize))> {
    let word = |r: u64| io.call::<1>("ioctl_superio_inw", &[r]).map(|v| v[0] as u16);
    let id = word(0x20)?;
    let chip = CHIPS.into_iter().find(|c| c.0 == id).ok_or_else(|| format!("unsupported Super I/O chip {id:04X}"))?;
    // Also tells the module which ports it may touch from now on.
    io.call::<0>("ioctl_find_bars", &[])?;
    io.call::<0>("ioctl_superio_outb", &[0x07, 0x04])?;
    let (a, b) = (word(0x60)?, word(0x60)?);
    if a != b || a < 0x100 || a & 0xF007 != 0 {
        return Err(format!("bad sensor base address {a:04X}/{b:04X}"));
    }
    Ok((a, chip))
}

fn inb(io: &Module, port: u16) -> Res<u8> {
    io.call::<1>("ioctl_pio_inb", &[port as u64]).map(|v| v[0] as u8)
}

fn outb(io: &Module, port: u16, v: u8) -> Res<()> {
    io.call::<0>("ioctl_pio_outb", &[port as u64, v as u64]).map(drop)
}

fn rpm(count: u16) -> Option<f32> {
    match count {
        0..=0x3F => None,
        0xFFFF => Some(0.0),
        c => Some(1_350_000.0 / (2.0 * c as f32)),
    }
}

fn temp(raw: u8) -> Option<f32> {
    matches!(raw, 1..=126).then_some(raw as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake(RefCell<[u8; 256]>);

    impl Regs for Fake {
        fn get(&self, r: u8) -> Option<u8> {
            Some(self.0.borrow()[r as usize])
        }
        fn put(&self, r: u8, v: u8) -> Option<()> {
            self.0.borrow_mut()[r as usize] = v;
            Some(())
        }
    }

    fn fake() -> Fake {
        let mut m = std::array::from_fn(|i| i as u8);
        m[BANK as usize] = 0;
        m[MAIN as usize] = 0b1010_0001;
        CONTROL.iter().for_each(|&r| m[r as usize] = 0x82);
        Fake(RefCell::new(m))
    }

    #[test]
    fn set_touches_only_its_channel_and_restore_undoes_it() {
        for ch in 0..6 {
            let chip = fake();
            let before = *chip.0.borrow();
            let saved = save(&chip, ch, true).unwrap();
            set(&chip, ch, 40.0, true).unwrap();
            let mut want = before;
            want[CONTROL[ch] as usize] = MANUAL;
            want[DUTY[ch] as usize] = 102;
            if ch < 3 {
                want[MAIN as usize] |= 1 << ch;
            }
            assert_eq!(*chip.0.borrow(), want);
            restore(&chip, &Saved::parse(&saved.to_text()).unwrap(), true).unwrap();
            assert_eq!(*chip.0.borrow(), before);
        }
    }

    #[test]
    fn other_chips_keep_their_low_control_bits() {
        let chip = fake();
        let before = *chip.0.borrow();
        let saved = save(&chip, 4, false).unwrap();
        set(&chip, 4, 100.0, false).unwrap();
        assert_eq!((chip.get(CONTROL[4]), chip.get(DUTY[4])), (Some(0x02), Some(255)));
        restore(&chip, &saved, false).unwrap();
        assert_eq!(*chip.0.borrow(), before);
    }

    #[test]
    fn refuses_unsafe_states() {
        let chip = fake();
        set(&chip, 3, 50.0, true).unwrap();
        assert!(save(&chip, 3, true).is_err(), "manual mode must never be saved as the firmware setting");
        assert_eq!(Saved::parse("3 127 80 0"), None);
        assert_eq!(Saved::parse("6 130 80 0"), None);
        assert_eq!(Saved::parse("3 130"), None);
        for bad in [-1.0, 100.5, f32::NAN] {
            assert!(set(&chip, 3, bad, true).is_err());
        }
        let before = *chip.0.borrow();
        chip.put(BANK, 0x20);
        assert!(set(&chip, 3, 60.0, true).is_err());
        chip.put(BANK, 0);
        assert_eq!(*chip.0.borrow(), before);
    }

    #[test]
    fn decodes_tach() {
        assert_eq!(rpm(0xFFFF), Some(0.0));
        assert_eq!(rpm(0x3F), None);
        assert_eq!(rpm(675), Some(1000.0));
    }

    #[test]
    fn rejects_bad_temperatures() {
        assert_eq!(temp(45), Some(45.0));
        for bad in [0, 127, 128, 255] {
            assert_eq!(temp(bad), None);
        }
    }
}
