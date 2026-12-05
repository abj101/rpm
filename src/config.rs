//! Profiles and fan settings. The app is elevated, so every loaded value is checked.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::Write, path::Path};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    /// Size of the window until the user has resized it (see `ui::width`): 1 or 2 times its pixels.
    pub scale: u8,
    pub active: String,
    /// No longer used: closing the window always leaves rpm in the tray. Files of older versions may have it.
    #[serde(default, skip_serializing)]
    pub quit_on_close: bool,
    /// The fans in the window do not turn. Off is not written: older versions refuse what they do not know.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub still_fans: bool,
    #[serde(default)]
    pub fans: Vec<FanCfg>,
    pub profiles: Vec<Profile>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Cpu,
    Pump,
    Case,
    Gpu,
    /// Treated like a pump: never stopped.
    Unknown,
}

/// Duties are percent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FanCfg {
    /// Matches `hw::Fan::id`.
    pub id: String,
    pub name: String,
    pub role: Role,
    pub min: f32,
    pub max: f32,
    pub start: f32,
    pub stop: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub cpu_ceiling: f32,
    pub gpu_ceiling: f32,
    /// How fast the temperature budget rises with load.
    pub gamma: f32,
    pub stop_case: bool,
    pub stop_gpu: bool,
    /// One quiet speed for every load, see `optimize::flat`. Not written when off, like `still_fans`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flat: bool,
    /// Executable names that switch to this profile.
    #[serde(default)]
    pub apps: Vec<String>,
    /// By fan id. A fan that is not listed stays under firmware control.
    #[serde(default)]
    pub fans: BTreeMap<String, Drive>,
}

/// Points are `[celsius, percent]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Drive {
    Firmware,
    Manual(f32),
    /// The higher of both curves wins. Either may be empty, not both.
    Curve {
        cpu: Vec<[f32; 2]>,
        gpu: Vec<[f32; 2]>,
    },
    /// Follow another fan with an offset in percent.
    Same {
        fan: String,
        offset: f32,
    },
}

impl Default for Config {
    fn default() -> Self {
        let p = |name: &str, cpu_ceiling, gpu_ceiling, gamma, stop_case, stop_gpu| Profile {
            name: name.into(),
            cpu_ceiling,
            gpu_ceiling,
            gamma,
            stop_case,
            stop_gpu,
            flat: false,
            apps: vec![],
            fans: BTreeMap::new(),
        };
        Self {
            version: 1,
            scale: 2,
            active: "Balanced".into(),
            quit_on_close: false,
            still_fans: false,
            fans: vec![],
            profiles: vec![
                p("Silent", 85.0, 78.0, 0.6, true, true),
                p("Balanced", 80.0, 72.0, 0.8, false, true),
                p("Gaming", 78.0, 68.0, 1.0, false, false),
                p("Max Cooling", 70.0, 60.0, 1.0, false, false),
            ],
        }
    }
}

impl Profile {
    /// The profile that calibration adds: as quiet as any load allows, and steady.
    pub fn one_curve() -> Self {
        Self {
            name: "One Curve".into(),
            cpu_ceiling: 85.0,
            gpu_ceiling: 78.0,
            gamma: 1.0,
            stop_case: false,
            stop_gpu: true,
            flat: true,
            apps: vec![],
            fans: BTreeMap::new(),
        }
    }
}

impl Config {
    /// A missing file gives defaults. A broken file is an error, so it is never silently overwritten.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        let c: Self = toml::from_str(&text).map_err(|e| e.to_string())?;
        c.check()?;
        Ok(c)
    }

    /// Writes a temp file, keeps the old one as .bak, then swaps.
    #[allow(dead_code)] // first caller is the Save button, T11
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.check()?;
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("tmp");
        let write = || -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            if path.exists() {
                fs::copy(path, path.with_extension("bak"))?;
            }
            fs::rename(&tmp, path)
        };
        write().map_err(|e| e.to_string())
    }

    pub fn check(&self) -> Result<(), String> {
        // `contains` is false for NaN, so NaN is rejected everywhere.
        let pct = |v: f32, what: &str| ok((0.0..=100.0).contains(&v), || format!("{what}: {v} is not 0-100%"));
        ok(self.version == 1, || format!("unknown config version {}", self.version))?;
        ok(matches!(self.scale, 1 | 2), || "scale must be 1 or 2".into())?;
        ok(self.profiles.iter().any(|p| p.name == self.active), || format!("no profile named {}", self.active))?;
        for (i, f) in self.fans.iter().enumerate() {
            ok(self.fans[..i].iter().all(|o| o.id != f.id), || format!("fan {} is listed twice", f.id))?;
            for v in [f.min, f.max, f.start, f.stop] {
                pct(v, &f.id)?;
            }
            ok(f.min <= f.max, || format!("{}: min is above max", f.id))?;
        }
        for (i, p) in self.profiles.iter().enumerate() {
            let n = &p.name;
            ok(self.profiles[..i].iter().all(|o| o.name != *n), || format!("profile {n} is listed twice"))?;
            ok((50.0..=90.0).contains(&p.cpu_ceiling), || format!("{n}: CPU ceiling must be 50-90 C"))?;
            ok((50.0..=83.0).contains(&p.gpu_ceiling), || format!("{n}: GPU ceiling must be 50-83 C"))?;
            ok((0.2..=3.0).contains(&p.gamma), || format!("{n}: gamma must be 0.2-3"))?;
            for (id, d) in &p.fans {
                check_drive(p, d).map_err(|e| format!("{n}/{id}: {e}"))?;
            }
        }
        Ok(())
    }
}

pub fn check_drive(p: &Profile, d: &Drive) -> Result<(), String> {
    let pct = |v: &f32| ok((0.0..=100.0).contains(v), || format!("{v} is not 0-100%"));
    match d {
        Drive::Firmware => Ok(()),
        Drive::Manual(v) => pct(v),
        Drive::Curve { cpu, gpu } => {
            ok(!(cpu.is_empty() && gpu.is_empty()), || "empty curve".into())?;
            for c in [cpu, gpu] {
                for [t, v] in c {
                    ok((0.0..=120.0).contains(t), || format!("bad temperature {t}"))?;
                    pct(v)?;
                }
                let rises = c.windows(2).all(|w| w[0][0] < w[1][0] && w[0][1] <= w[1][1]);
                ok(rises, || "curve must rise from left to right".into())?;
            }
            Ok(())
        }
        Drive::Same { fan, offset } => {
            ok((-50.0..=50.0).contains(offset), || "offset must be within 50%".into())?;
            // One hop only, which also rules out loops.
            let target = p.fans.get(fan);
            ok(target.is_some_and(|d| !matches!(d, Drive::Same { .. })), || format!("cannot follow {fan}"))
        }
    }
}

fn ok(cond: bool, msg: impl FnOnce() -> String) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Config {
        let mut c = Config::default();
        c.fans.push(FanCfg {
            id: "ite/3".into(),
            name: "Front".into(),
            role: Role::Case,
            min: 20.0,
            max: 100.0,
            start: 31.0,
            stop: 16.0,
        });
        let f = &mut c.profiles[1].fans;
        f.insert("ite/3".into(), Drive::Curve { cpu: vec![[40.0, 20.0], [80.0, 70.0]], gpu: vec![] });
        f.insert("ite/4".into(), Drive::Same { fan: "ite/3".into(), offset: 5.0 });
        f.insert("ite/1".into(), Drive::Manual(30.0));
        f.insert("ite/0".into(), Drive::Firmware);
        c
    }

    #[test]
    fn round_trips_and_keeps_backup() {
        let dir = std::env::temp_dir().join(format!("rpm-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        Config::default().save(&path).unwrap();
        sample().save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), sample());
        assert_eq!(Config::load(&path.with_extension("bak")).unwrap(), Config::default());
        fs::write(&path, "scale = 1").unwrap();
        assert!(Config::load(&path).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_bad_values() {
        let bad: [fn(&mut Config); 8] = [
            |c| c.scale = 3,
            |c| c.active = "nope".into(),
            |c| c.fans[0].min = f32::NAN,
            |c| c.fans.push(c.fans[0].clone()),
            |c| c.profiles[0].cpu_ceiling = 110.0,
            |c| drop(c.profiles[1].fans.insert("ite/1".into(), Drive::Manual(101.0))),
            |c| {
                let cpu = vec![[40.0, 50.0], [60.0, 30.0]];
                c.profiles[1].fans.insert("ite/3".into(), Drive::Curve { cpu, gpu: vec![] });
            },
            |c| drop(c.profiles[1].fans.insert("ite/3".into(), Drive::Same { fan: "ite/4".into(), offset: 0.0 })),
        ];
        assert!(sample().check().is_ok());
        for (i, f) in bad.iter().enumerate() {
            let mut c = sample();
            f(&mut c);
            assert!(c.check().is_err(), "case {i} was accepted");
        }
    }
}
