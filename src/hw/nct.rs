// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at http://mozilla.org/MPL/2.0/.
// Register layout from LibreHardwareMonitor (Nct677X.cs, LpcIO.cs, LpcPort.cs).
// Copyright (C) LibreHardwareMonitor and Contributors.
// Partial Copyright (C) Michael Möller <mmoeller@openhardwaremonitor.org> and Contributors.

//! Nuvoton NCT6791D to NCT6799D Super I/O chips, found on most ASUS and many ASRock and MSI boards.
//! MSI boards with the NCT6687D talk through an embedded controller instead and are not covered.
//! Not yet tried on real Nuvoton hardware.

use super::{Fan, Mode, Res, Snapshot, Temp, pawnio::*};

/// Register addresses are bank << 8 | index. The bank is selected at 0x4E before every access.
const BANK: u8 = 0x4E;
const CONTROL: [u16; 7] = [0x102, 0x202, 0x302, 0x802, 0x902, 0xA02, 0xB02];
const COMMAND: [u16; 7] = [0x109, 0x209, 0x309, 0x809, 0x909, 0xA09, 0xB09];
/// What the output really is. The NCT6797D and later moved the last two.
const OUT_OLD: [u16; 7] = [0x001, 0x003, 0x011, 0x013, 0x015, 0x017, 0x029];
const OUT_NEW: [u16; 7] = [0x001, 0x003, 0x011, 0x013, 0x015, 0xA09, 0xB09];
/// 13-bit counters: high byte here, low five bits in the next register.
const TACH: [u16; 7] = [0x4B0, 0x4B2, 0x4B4, 0x4B6, 0x4B8, 0x4BA, 0x4CC];
/// SYSTIN, CPUTIN, AUXTIN0-3 as whole degrees. Fixed sources, unlike the PECI and PCH readings.
const TEMP: [u16; 6] = [0x490, 0x491, 0x492, 0x493, 0x494, 0x495];
/// Bit 7 of the bank register picks the high byte of the vendor id.
const VENDOR: (u16, u16) = (0x804F, 0x004F);

// ponytail: Nuvoton pin names; ASUS and ASRock print other names on the board. Add per-board labels with the first board.
const FANS: [&str; 7] = ["System Fan", "CPU Fan", "Aux Fan 1", "Aux Fan 2", "Aux Fan 3", "Aux Fan 4", "Aux Fan 5"];
const TEMPS: [&str; 6] = ["System", "CPU socket", "Auxiliary 1", "Auxiliary 2", "Auxiliary 3", "Auxiliary 4"];

/// Chip id and revision at port 0x2E, fans, and whether the chip uses `OUT_NEW`. From LibreHardwareMonitor (LpcIO.cs).
/// 0xD42A is also the NCT5585D on one board; 0xD802 is also the NCT6796D-S. Both share these registers.
const CHIPS: [(u16, usize, bool); 10] = [
    (0xC803, 6, false), // NCT6791D
    (0xC911, 6, false), // NCT6792D
    (0xC913, 6, false), // NCT6792D-A
    (0xD121, 6, false), // NCT6793D
    (0xD352, 6, false), // NCT6795D
    (0xD423, 6, false), // NCT6796D
    (0xD42A, 7, false), // NCT6796D-R
    (0xD451, 7, true),  // NCT6797D
    (0xD42B, 7, true),  // NCT6798D
    (0xD802, 7, true),  // NCT6799D
];

/// Control mode 0 in bits 7-4 is a fixed duty. Anything else is a firmware curve or cruise mode.
/// Bits 3-0 are kept, as LibreHardwareMonitor does.
const MODE: u8 = 0xF0;

/// Single register access. Lets the write logic run against a fake chip in tests.
trait Regs {
    fn get(&self, r: u16) -> Option<u8>;
    fn put(&self, r: u16, v: u8) -> Option<()>;
}

/// What the firmware had programmed for one channel. Only `save` and `parse` make one, and both
/// insist that the firmware was in charge, so restoring it always hands control back.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    channel: usize,
    control: u8,
    command: u8,
}

impl Saved {
    pub fn channel(&self) -> usize {
        self.channel
    }

    pub fn to_text(&self) -> String {
        format!("{} {} {}", self.channel, self.control, self.command)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let n: Vec<u8> = text.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let [channel, control, command] = n[..] else { return None };
        (channel < 7 && firmware(control)).then_some(Self { channel: channel as usize, control, command })
    }
}

fn firmware(control: u8) -> bool {
    control & MODE != 0
}

fn save(chip: &impl Regs, channel: usize) -> Res<Saved> {
    let get = |r| chip.get(r).ok_or("fan chip did not answer");
    let s = Saved { channel, control: get(CONTROL[channel])?, command: get(COMMAND[channel])? };
    if !firmware(s.control) {
        return Err(
            "the motherboard is not in charge of this fan; another program or the BIOS left it in manual mode".into()
        );
    }
    Ok(s)
}

/// Same order as LibreHardwareMonitor: manual mode first, then the duty.
fn set(chip: &impl Regs, channel: usize, percent: f32) -> Res<()> {
    if !(0.0..=100.0).contains(&percent) {
        return Err(format!("bad duty {percent}"));
    }
    let duty = super::ite::duty_byte(percent);
    let write = || {
        let manual = chip.get(CONTROL[channel])? & !MODE;
        chip.put(CONTROL[channel], manual)?;
        chip.put(COMMAND[channel], duty)?;
        (chip.get(CONTROL[channel])? == manual && chip.get(COMMAND[channel])? == duty).then_some(())
    };
    write().ok_or_else(|| "fan chip did not accept the new duty".into())
}

fn restore(chip: &impl Regs, s: &Saved) -> Res<()> {
    let write = || {
        chip.put(CONTROL[s.channel], s.control)?;
        chip.put(COMMAND[s.channel], s.command)?;
        // The command register may move on its own once the firmware is back in charge.
        (chip.get(CONTROL[s.channel])? == s.control).then_some(())
    };
    write().ok_or_else(|| "fan chip did not accept the restore".into())
}

pub struct Nct {
    io: Module,
    bus: BusLock,
    base: u16,
    fans: usize,
    out: [u16; 7],
}

impl Nct {
    pub fn open() -> Res<Self> {
        let io = Module::load(include_bytes!("../../modules/LpcIO.bin"))?;
        let bus = BusLock::new(ISA)?;
        let (base, (id, fans, new)) = {
            let _g = bus.lock()?;
            io.call::<0>("ioctl_select_slot", &[0])?;
            // Enter configuration mode, look up the base address, and always leave again.
            let found = outb(&io, 0x2E, 0x87).and_then(|()| outb(&io, 0x2E, 0x87)).and_then(|()| find_base(&io));
            outb(&io, 0x2E, 0xAA)?;
            found?
        };
        let nct = Self { io, bus, base, fans, out: if new { OUT_NEW } else { OUT_OLD } };
        {
            let _g = nct.bus.lock()?;
            let vendor = || Some(u16::from_be_bytes([nct.get(VENDOR.0)?, nct.get(VENDOR.1)?]));
            if vendor() != Some(0x5CA3) {
                return Err(format!("Nuvoton chip {id:04X} does not answer as expected"));
            }
        }
        Ok(nct)
    }

    fn check(&self, channel: usize) -> Res<usize> {
        if channel < self.fans { Ok(channel) } else { Err(format!("this chip has no fan {channel}")) }
    }

    pub fn save(&self, channel: usize) -> Res<Saved> {
        let _g = self.bus.lock()?;
        save(self, self.check(channel)?)
    }

    pub fn set(&self, channel: usize, percent: f32) -> Res<()> {
        let _g = self.bus.lock()?;
        set(self, self.check(channel)?, percent)
    }

    pub fn restore(&self, s: &Saved) -> Res<()> {
        let _g = self.bus.lock()?;
        restore(self, s)
    }

    pub fn read(&self, s: &mut Snapshot) {
        let guard = self.bus.lock();
        let reg = |r| if guard.is_ok() { self.get(r) } else { None };
        for (i, &r) in TEMP.iter().enumerate() {
            s.temps.push(Temp { id: format!("nct/temp{i}"), name: TEMPS[i].into(), celsius: reg(r).and_then(temp) });
        }
        for i in 0..self.fans {
            let count = || Some((reg(TACH[i])? as u16) << 5 | (reg(TACH[i] + 1)? & 0x1F) as u16);
            let mode = match reg(CONTROL[i]) {
                None => Mode::Unknown,
                Some(c) if firmware(c) => Mode::Firmware,
                Some(_) => Mode::Software,
            };
            s.fans.push(Fan {
                id: format!("nct/{i}"),
                name: FANS[i].into(),
                rpm: count().and_then(rpm),
                mode,
                duty: if mode == Mode::Software { reg(self.out[i]).map(|d| d as f32 / 2.55) } else { None },
            });
        }
    }
}

/// Hold the bus lock for all of these.
// ponytail: unlike ite.rs, no read-back of the address port, which Nuvoton does not document; the bus lock is the guard.
impl Regs for Nct {
    fn get(&self, r: u16) -> Option<u8> {
        self.select(r)?;
        inb(&self.io, self.base + 6).ok()
    }

    fn put(&self, r: u16, v: u8) -> Option<()> {
        self.select(r)?;
        outb(&self.io, self.base + 6, v).ok()
    }
}

impl Nct {
    fn select(&self, r: u16) -> Option<()> {
        let (addr, data) = (self.base + 5, self.base + 6);
        outb(&self.io, addr, BANK).ok()?;
        outb(&self.io, data, (r >> 8) as u8).ok()?;
        outb(&self.io, addr, r as u8).ok()
    }
}

/// The sensor base address, and the chip's id, fans and register table.
fn find_base(io: &Module) -> Res<(u16, (u16, usize, bool))> {
    let word = |r: u64| io.call::<1>("ioctl_superio_inw", &[r]).map(|v| v[0] as u16);
    let id = word(0x20)?;
    let chip = CHIPS.into_iter().find(|c| c.0 == id).ok_or_else(|| format!("unsupported Super I/O chip {id:04X}"))?;
    // Also tells the module which ports it may touch from now on.
    io.call::<0>("ioctl_find_bars", &[])?;
    // Logical device 0x0B is the hardware monitor.
    io.call::<0>("ioctl_superio_outb", &[0x07, 0x0B])?;
    let (a, b) = (word(0x60)?, word(0x60)?);
    if a != b || a < 0x100 || a & 0xF007 != 0 {
        return Err(format!("bad sensor base address {a:04X}/{b:04X}"));
    }
    // Some firmware locks the sensor registers against port access. Bit 4 of 0x28 unlocks them.
    let lock = io.call::<1>("ioctl_superio_inb", &[0x28])?[0] as u8;
    if lock & 0x10 != 0 {
        io.call::<0>("ioctl_superio_outb", &[0x28, (lock & !0x10) as u64])?;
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
        0..0x15 => None,
        0x1FFF.. => Some(0.0),
        c => Some(1_350_000.0 / c as f32),
    }
}

fn temp(raw: u8) -> Option<f32> {
    matches!(raw as i8, 1..=125).then_some(raw as i8 as f32)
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
        let mut m = BTreeMap::new();
        for ch in 0..7 {
            m.insert(CONTROL[ch], 0x41 + ch as u8); // SmartFan IV, with low bits that must come back
            m.insert(COMMAND[ch], 0x30 + ch as u8);
        }
        Fake(RefCell::new(m))
    }

    #[test]
    fn set_touches_only_its_channel_and_restore_undoes_it() {
        for ch in 0..7 {
            let chip = fake();
            let before = chip.0.borrow().clone();
            let saved = save(&chip, ch).unwrap();
            set(&chip, ch, 40.0).unwrap();
            let mut want = before.clone();
            want.insert(CONTROL[ch], 1 + ch as u8);
            want.insert(COMMAND[ch], 102);
            assert_eq!(*chip.0.borrow(), want);
            restore(&chip, &Saved::parse(&saved.to_text()).unwrap()).unwrap();
            assert_eq!(*chip.0.borrow(), before);
        }
    }

    #[test]
    fn refuses_unsafe_states() {
        let chip = fake();
        set(&chip, 3, 50.0).unwrap();
        assert!(save(&chip, 3).is_err(), "manual mode must never be saved as the firmware setting");
        assert_eq!(Saved::parse("3 15 80"), None);
        assert_eq!(Saved::parse("7 64 80"), None);
        assert_eq!(Saved::parse("3 64"), None);
        assert_eq!(Saved::parse("3 64 80"), Some(Saved { channel: 3, control: 64, command: 80 }));
        for bad in [-1.0, 100.5, f32::NAN] {
            assert!(set(&chip, 3, bad).is_err());
        }
        // A chip that drops a register must not count as done.
        chip.0.borrow_mut().remove(&COMMAND[2]);
        assert!(set(&chip, 2, 60.0).is_err());
    }

    #[test]
    fn decodes_tach() {
        assert_eq!(rpm(0x1FFF), Some(0.0));
        assert_eq!(rpm(0x14), None);
        assert_eq!(rpm(1350), Some(1000.0));
    }

    #[test]
    fn rejects_bad_temperatures() {
        assert_eq!(temp(45), Some(45.0));
        for bad in [0, 126, 0x80, 0xFF] {
            assert_eq!(temp(bad), None);
        }
    }
}
