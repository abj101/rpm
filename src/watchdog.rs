//! Second process that gives the fans back when the app dies or hangs.
//!
//! The app holds one end of a pipe. It names each fan before taking it and sends an empty line every
//! second. A closed pipe means the app is gone; silence means it hangs. A normal quit takes the same
//! path, so the rescue code runs every day and not only in emergencies.

use crate::hw::{
    Res,
    ite::{Ite, Saved},
    nct::{self, Nct},
    adl::Adl,
    ec::{self, Ec},
    igcl::Igcl,
    nvml::Nvml,
};
use std::{
    cell::OnceCell,
    io::{BufRead, BufReader, Read, Write, stdin, stdout},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::mpsc::{Receiver, RecvTimeoutError, channel},
    thread::{sleep, spawn},
    time::Duration,
};
use windows::Win32::{
    Foundation::HANDLE,
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject},
};

/// The app counts as hung after this many ticks without a beat. Counting ticks instead of reading a
/// clock means that a sleeping PC does not look like a hung app.
const SILENT_TICKS: u32 = 6;
const TICK: Duration = Duration::from_millis(500);
/// Exit code of an app that the watchdog had to kill.
pub const HUNG: u32 = 70;

/// A fan the app controls, with what is needed to give it back.
#[derive(Clone, Debug, PartialEq)]
pub enum Taken {
    Board(Saved),
    Nct(nct::Saved),
    Ec(ec::Saved),
    Gpu { gpu: usize, fan: u32 },
    Amd { gpu: usize },
    Intel { gpu: usize, fan: u32 },
}

impl Taken {
    /// The id of this fan, as in `hw::Fan`.
    pub fn fan(&self) -> String {
        match self {
            Taken::Board(s) => format!("ite/{}", s.channel()),
            Taken::Nct(s) => format!("nct/{}", s.channel()),
            Taken::Ec(s) => format!("ec/{}", s.channel()),
            Taken::Gpu { gpu, fan } => format!("nvml{gpu}/{fan}"),
            Taken::Amd { gpu } => format!("adl{gpu}/0"),
            Taken::Intel { gpu, fan } => format!("igcl{gpu}/{fan}"),
        }
    }

    pub fn to_text(&self) -> String {
        match self {
            Taken::Board(s) => format!("board {}", s.to_text()),
            Taken::Nct(s) => format!("nct {}", s.to_text()),
            Taken::Ec(s) => format!("ec {}", s.to_text()),
            Taken::Gpu { gpu, fan } => format!("gpu {gpu} {fan}"),
            Taken::Amd { gpu } => format!("amd {gpu}"),
            Taken::Intel { gpu, fan } => format!("intel {gpu} {fan}"),
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        match line.split_once(' ')? {
            ("board", s) => Saved::parse(s).map(Taken::Board),
            ("nct", s) => nct::Saved::parse(s).map(Taken::Nct),
            ("ec", s) => ec::Saved::parse(s).map(Taken::Ec),
            ("gpu", s) => {
                let (gpu, fan) = s.split_once(' ')?;
                Some(Taken::Gpu { gpu: gpu.parse().ok()?, fan: fan.parse().ok()? })
            }
            ("amd", s) => Some(Taken::Amd { gpu: s.parse().ok()? }),
            ("intel", s) => {
                let (gpu, fan) = s.split_once(' ')?;
                Some(Taken::Intel { gpu: gpu.parse().ok()?, fan: fan.parse().ok()? })
            }
            _ => None,
        }
    }
}

/// The app's side. Dropping it gives all fans back.
pub struct Watchdog {
    child: Child,
    pipe: Option<ChildStdin>,
    replies: BufReader<ChildStdout>,
    taken: Vec<Taken>,
}

impl Watchdog {
    pub fn start() -> Res<Self> {
        let err = |e: std::io::Error| format!("cannot start the watchdog: {e}");
        let mut child = Command::new(std::env::current_exe().map_err(err)?)
            .args(["--watchdog", &std::process::id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(err)?;
        let pipe = child.stdin.take();
        let replies = BufReader::new(child.stdout.take().unwrap());
        Ok(Self { child, pipe, replies, taken: Vec::new() })
    }

    /// Call before the first write to a fan, and do not write if this fails.
    pub fn guard(&mut self, t: Taken) -> Res<()> {
        self.send(&t.to_text())?;
        let mut reply = String::new();
        match self.replies.read_line(&mut reply) {
            Ok(_) if reply.trim() == "ok" => {
                self.taken.push(t);
                Ok(())
            }
            _ => Err("the watchdog did not accept the fan".into()),
        }
    }

    /// Call every second from the thread that controls the fans, never from a helper thread.
    /// After an error nobody protects the fans any more: drop this and stop writing.
    pub fn beat(&mut self) -> Res<()> {
        self.send("")
    }

    /// Stop writing to the fans before calling this.
    pub fn release(mut self) -> Res<()> {
        self.finish()
    }

    /// For the hardware test.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }

    fn send(&mut self, line: &str) -> Res<()> {
        let pipe = self.pipe.as_mut().ok_or("the watchdog is closed")?;
        pipe.write_all(format!("{line}\n").as_bytes()).map_err(|e| format!("the watchdog is gone: {e}"))
    }

    fn finish(&mut self) -> Res<()> {
        if self.pipe.take().is_none() {
            return Ok(()); // already done
        }
        let mut problem = String::new();
        let _ = self.replies.read_to_string(&mut problem);
        if self.child.wait().is_ok_and(|s| s.success()) {
            return Ok(());
        }
        // It died or failed, so do its job here.
        restore(std::mem::take(&mut self.taken)).map_err(|e| format!("{e} (watchdog: {})", problem.trim()))
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// The watchdog process itself.
pub fn run(pid: &str) -> i32 {
    // Opened now, while the app certainly exists, so the handle can never mean another process.
    let app = pid
        .parse()
        .ok()
        .and_then(|pid| unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid).ok() });
    let Some(app) = app else { return 2 };
    let (tx, rx) = channel();
    spawn(move || stdin().lines().map_while(Result::ok).try_for_each(|l| tx.send(l)));
    // Not println!, which panics when the app is already gone.
    let say = |s: &str| drop(writeln!(stdout(), "{s}").and_then(|()| stdout().flush()));
    let (taken, end) = watch(&rx, TICK, say);
    if end == End::Silent {
        kill(app);
    }
    match restore(taken) {
        Ok(()) => 0,
        Err(e) => {
            say(&e);
            1
        }
    }
}

/// A hung app may hold the bus lock, or wake up later and write again. Only its death rules out both.
fn kill(app: HANDLE) {
    unsafe {
        let _ = TerminateProcess(app, HUNG);
        WaitForSingleObject(app, 1000);
    }
}

#[derive(Debug, PartialEq)]
enum End {
    Closed,
    Silent,
}

/// Returns when the fans must be given back. Silence does not matter until a fan is taken.
fn watch(rx: &Receiver<String>, tick: Duration, reply: impl Fn(&str)) -> (Vec<Taken>, End) {
    let mut taken = Vec::new();
    let mut silent = 0;
    loop {
        match rx.recv_timeout(tick) {
            Ok(line) => {
                silent = 0;
                if line.is_empty() {
                    continue;
                }
                match Taken::parse(&line) {
                    Some(t) => {
                        taken.push(t);
                        reply("ok");
                    }
                    None => reply("bad"),
                }
            }
            Err(RecvTimeoutError::Disconnected) => return (taken, End::Closed),
            Err(RecvTimeoutError::Timeout) if taken.is_empty() => {}
            Err(RecvTimeoutError::Timeout) => {
                silent += 1;
                if silent == SILENT_TICKS {
                    return (taken, End::Silent);
                }
            }
        }
    }
}

/// Opens the devices only now: NVML costs 19 MB, and handles from before a sleep may be dead.
pub fn restore(mut taken: Vec<Taken>) -> Res<()> {
    // The CPU fan must not wait for the graphics driver.
    taken.sort_by_key(|t| !matches!(t, Taken::Board(_) | Taken::Nct(_) | Taken::Ec(_)));
    let mut last = String::new();
    for _ in 0..100 {
        let (ite, nct, ec, nvml, adl, igcl) =
            (OnceCell::new(), OnceCell::new(), OnceCell::new(), OnceCell::new(), OnceCell::new(), OnceCell::new());
        taken.retain(|t| {
            let r = match t {
                Taken::Board(s) => {
                    ite.get_or_init(Ite::open).as_ref().map_err(String::clone).and_then(|i| i.restore(s))
                }
                Taken::Nct(s) => nct.get_or_init(Nct::open).as_ref().map_err(String::clone).and_then(|n| n.restore(s)),
                Taken::Ec(s) => ec.get_or_init(Ec::open).as_ref().map_err(String::clone).and_then(|e| e.restore(s)),
                Taken::Gpu { gpu, fan } => {
                    nvml.get_or_init(Nvml::open).as_ref().map_err(String::clone).and_then(|n| n.auto(*gpu, *fan))
                }
                Taken::Amd { gpu } => adl.get_or_init(Adl::open).as_ref().map_err(String::clone).and_then(|a| a.auto(*gpu)),
                Taken::Intel { gpu, fan } => {
                    igcl.get_or_init(Igcl::open).as_ref().map_err(String::clone).and_then(|i| i.auto(*gpu, *fan))
                }
            };
            r.map_err(|e| last = e).is_err()
        });
        if taken.is_empty() {
            return Ok(());
        }
        sleep(Duration::from_millis(250));
    }
    Err(format!("could not give {} fans back: {last}", taken.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const T: Duration = Duration::from_millis(20);

    #[test]
    fn closed_pipe_returns_every_accepted_fan() {
        let (tx, rx) = channel();
        let fans = [Taken::Board(Saved::parse("3 130 80 7").unwrap()), Taken::Gpu { gpu: 0, fan: 1 }];
        // The third one has bit 7 clear: not a firmware setting.
        for l in [&fans[0].to_text(), "", &fans[1].to_text(), "board 3 127 80 7", "gpu 0", "junk"] {
            tx.send(l.to_string()).unwrap();
        }
        drop(tx);
        let said = RefCell::new(vec![]);
        let got = watch(&rx, T, |s| said.borrow_mut().push(s.to_string()));
        assert_eq!(got, (fans.to_vec(), End::Closed));
        assert_eq!(*said.borrow(), ["ok", "ok", "bad", "bad", "bad"]);
    }

    #[test]
    fn silence_counts_only_while_a_fan_is_taken() {
        let (tx, rx) = channel();
        let app = spawn(move || {
            sleep(T * SILENT_TICKS * 2); // nothing taken yet
            tx.send("gpu 0 0".into()).unwrap();
            for _ in 0..SILENT_TICKS * 2 {
                sleep(T);
                tx.send(String::new()).unwrap();
            }
            let hung = std::time::Instant::now();
            sleep(T * SILENT_TICKS * 10);
            drop(tx);
            hung
        });
        let (taken, end) = watch(&rx, T, |_| {});
        let ended = std::time::Instant::now();
        assert_eq!((taken.len(), end), (1, End::Silent));
        assert!(ended > app.join().unwrap(), "must not give up while beats arrive");
    }
}
