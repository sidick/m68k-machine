//! The 68k and the PowerPC at the same time, again and again (`docs/smp-plan.md` section 5.8, item 6): runs `machine-hosted` with the images of
//! `scripts/ppc-soak-images.sh` and looks at what comes out. An example, and no test, because it takes hours, and so that it also runs where
//! there is nothing but this program, the runner and the images (`scripts/ppc-soak-proxmox.sh`).
//!
//! ```sh
//! ppc-soak RUNNER IMAGES ROUNDS [PARALLEL [FIRST-SEED]]
//! ppc-soak --times RUNNER IMAGES
//! ```
//!
//! A round is four boots of the Amiga: the 16 WarpOS programs, whose files have to be those that `--cpu-speed fixed` gives; the 68k's bzip2 and the
//! PowerPC's at once, whose files have to be those of turns; switchprobe, to its end; and PPCProbe with a restart of the Amiga after each, several times. Its seed decides the
//! delays (`--ppc-jitter`): every fourth round is without. Every fifth has the PowerPC without native code.
//!
//! `--times`: how long the two bzip2s take, in turns and with the thread: each alone, both at once (`two`), and that without a higher priority for
//! the PowerPC's (`first`).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The files of a volume, by name, with a sum of what is in them.
type Files = BTreeMap<String, (usize, u64)>;

struct Kind {
    name: &'static str,
    /// The disk that it boots from, and the volume with the programs, of which each run gets a copy.
    disk: &'static str,
    work: Option<&'static str>,
    /// How its files are made for comparison: without a thread.
    reference: &'static [&'static str],
    /// It is over when this has come so often.
    last: (&'static str, usize),
    /// These have to come so often by then.
    wanted: &'static [(&'static str, usize)],
    /// Much longer than it takes on a slow host with other work.
    patience: Duration,
}

const KINDS: [Kind; 4] = [
    Kind {
        name: "programs",
        disk: "warpos.hdf",
        work: Some("warpos-work.hdf"),
        reference: &["--cpu-speed", "fixed"],
        last: ("WARPOS done", 1),
        // One of them returns 7, as its test wants.
        wanted: &[STARTED, (": return code 0", 15), (": return code 7", 1)],
        patience: Duration::from_secs(400),
    },
    Kind {
        name: "both",
        disk: "warpos.hdf",
        work: Some("both-work.hdf"),
        // Minutes at `fixed`.
        reference: &["--ppc-thread", "off"],
        last: ("BOTH done", 1),
        wanted: &[STARTED, ("BOTH test 0", 1)],
        patience: Duration::from_secs(400),
    },
    Kind {
        name: "switches",
        disk: "switch.hdf",
        work: None,
        reference: &[],
        last: ("switchprobe: return code", 1),
        wanted: &[
            STARTED,
            ("PPCPROBE result: ALL PASS", 1),
            ("# done", 1),
            ("switchprobe: return code 0", 1),
        ],
        patience: Duration::from_secs(600),
    },
    Kind {
        name: "restarts",
        disk: "again.hdf",
        work: None,
        reference: &[],
        last: ("PPCProbe: return code", 8),
        wanted: &[
            (STARTED.0, 8),
            ("PPCPROBE result: ALL PASS", 8),
            ("PPCProbe: return code 0", 8),
        ],
        patience: Duration::from_secs(600),
    },
];

/// The two halves of `powerpc.library` have found each other. Without this PPCProbe passes all the same, and so do most programs.
const STARTED: (&str, usize) = ("[PPC.m68k] Interrupt received", 1);

/// None of these may come.
const BAD: [&str; 6] = [
    "ppc: STUCK",
    "ppc: Exception",
    "panicked",
    "WEDGED",
    "HALTED",
    ": FAIL",
];

struct Disk(Vec<u8>);

impl amiga_ffs::BlockSource for Disk {
    type Error = &'static str;
    fn block_size(&self) -> usize {
        512
    }
    fn read_block(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Self::Error> {
        let at = usize::try_from(lba)
            .ok()
            .and_then(|lba| lba.checked_mul(512));
        let block = at.and_then(|at| self.0.get(at..at.checked_add(512)?));
        buf.copy_from_slice(block.ok_or("no such block")?);
        Ok(())
    }
    fn block_count(&self) -> Option<u64> {
        Some(self.0.len() as u64 / 512)
    }
}

/// What the guest has left in the drawer `out`.
fn files(image: &Path) -> Result<Files, String> {
    let data = std::fs::read(image).map_err(|e| e.to_string())?;
    let mut volume = amiga_ffs::Volume::open(Disk(data), None).map_err(|e| format!("{e:?}"))?;
    let root = volume.root_lba();
    let out = volume.lookup(root, b"out").map_err(|e| format!("{e:?}"))?;
    let out = out.ok_or("no drawer `out`")?.lba;
    let mut files = Files::new();
    for entry in volume.read_dir(out).map_err(|e| format!("{e:?}"))? {
        let data = volume.read_file(entry.lba);
        let data = data.map_err(|e| format!("{e:?}"))?;
        let sum = data.iter().fold(0xcbf2_9ce4_8422_2325_u64, |sum, &byte| {
            (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
        let name = String::from_utf8_lossy(&entry.name).into_owned();
        files.insert(name, (data.len(), sum));
    }
    Ok(files)
}

struct Soak {
    runner: PathBuf,
    images: PathBuf,
    count: AtomicU32,
}

impl Soak {
    /// One boot. The lines it said, with the time of each, and the files it made. The error has its last lines.
    fn boot(
        &self,
        kind: &Kind,
        more: &[String],
    ) -> Result<(Vec<(Instant, String)>, Files), String> {
        let image = |name: &str| self.images.join(name);
        let mut command = Command::new(&self.runner);
        command
            .arg("--rom")
            .arg(image("kickstart.rom"))
            .arg("--hostblk")
            .arg(image(kind.disk))
            .arg("--boot-module")
            .arg(image("powerpc.library"))
            .arg("--ppc-rom")
            .arg(image("ppc.rom"))
            .args(["--fast-ram-mb", "128", "--dtboard", "--pcibridge=pcie"])
            .args(["--max-instructions", "0", "--max-frames", "0"])
            .args(more);
        let number = self.count.fetch_add(1, Ordering::Relaxed);
        let name = format!("ppc-soak-{}-{number}.hdf", std::process::id());
        let copy = std::env::temp_dir().join(name);
        if let Some(work) = kind.work {
            std::fs::copy(image(work), &copy).map_err(|e| format!("{work}: {e}"))?;
            command.arg("--pktvol").arg(&copy).arg("--pktvol-writable");
        }
        let start = Instant::now();
        let end = start + kind.patience;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{}: {e}", self.runner.display()))?;
        let (tell, told) = mpsc::channel();
        let outputs: [Box<dyn std::io::Read + Send>; 2] = [
            Box::new(child.stdout.take().unwrap()),
            Box::new(child.stderr.take().unwrap()),
        ];
        for output in outputs {
            let tell = tell.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(output).split(b'\n') {
                    let Ok(line) = line else { break };
                    let line = String::from_utf8_lossy(&line).into_owned();
                    if tell.send((Instant::now(), line)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tell);
        let mut lines: Vec<(Instant, String)> = Vec::new();
        let count = |lines: &[(Instant, String)], what: &str| {
            lines.iter().filter(|(_, line)| line.contains(what)).count()
        };
        let mut wrong = None;
        while wrong.is_none() && count(&lines, kind.last.0) < kind.last.1 {
            match told.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(line) => {
                    let bad = BAD.iter().any(|bad| line.1.contains(bad));
                    wrong = bad.then(|| "said something bad".to_owned());
                    lines.push(line);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => wrong = Some("not in time".to_owned()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    wrong = Some("ended by itself".to_owned());
                }
            }
        }
        // What belongs to the last line, as a panic, may still come. Then the volume is as the guest left it.
        std::thread::sleep(Duration::from_millis(300));
        let _ = child.kill();
        let _ = child.wait();
        lines.extend(told.try_iter());
        if wrong.is_none() && BAD.iter().any(|bad| count(&lines, bad) != 0) {
            wrong = Some("said something bad".to_owned());
        }
        for (what, times) in kind.wanted {
            let found = count(&lines, what);
            if wrong.is_none() && found != *times {
                wrong = Some(format!("{what:?} {found} times, not {times}"));
            }
        }
        let files = match (&wrong, kind.work) {
            (None, Some(_)) => files(&copy),
            _ => Ok(Files::new()),
        };
        let _ = std::fs::remove_file(&copy);
        let files = files.unwrap_or_else(|e| {
            wrong = Some(format!("the volume: {e}"));
            Files::new()
        });
        match wrong {
            None => Ok((lines, files)),
            Some(wrong) => {
                // With the last of what it says twice a second, which has its speed.
                let (often, said): (Vec<_>, Vec<_>) =
                    (lines.iter()).partition(|(_, line)| line.contains("progress"));
                let last = said[said.len().saturating_sub(25)..].iter();
                let last: Vec<String> = (last.chain(often.last()))
                    .map(|(at, line)| format!("{:7.1} {line}", (*at - start).as_secs_f64()))
                    .collect();
                Err(format!("{wrong}\n    {}", last.join("\n    ")))
            }
        }
    }

    fn round(&self, seed: u32, expected: &[Files]) -> u32 {
        let mut more = vec!["--ppc-thread".to_owned(), "on".to_owned()];
        if !seed.is_multiple_of(4) {
            more.extend(["--ppc-jitter".to_owned(), seed.to_string()]);
        }
        if seed.is_multiple_of(5) {
            more.extend(["--ppc-jit".to_owned(), "off".to_owned()]);
        }
        let mut failed = 0;
        for (kind, expected) in KINDS.iter().zip(expected) {
            let start = Instant::now();
            let result = match self.boot(kind, &more) {
                Ok((_, files)) if files != *expected => {
                    let other = files
                        .iter()
                        .filter(|(name, sum)| expected.get(*name) != Some(sum));
                    let other: Vec<&String> = other.map(|(name, _)| name).collect();
                    Err(format!(
                        "{} files, not {}; other ones: {other:?}",
                        files.len(),
                        expected.len()
                    ))
                }
                Ok(_) => Ok(()),
                Err(e) => Err(e),
            };
            let seconds = start.elapsed().as_secs();
            match result {
                Ok(()) => println!("SOAK {seed} {}: good, {seconds} s", kind.name),
                Err(e) => {
                    failed += 1;
                    println!("SOAK {seed} {}: BAD after {seconds} s: {e}", kind.name);
                }
            }
        }
        failed
    }

    /// Seconds between the two lines.
    fn time(lines: &[(Instant, String)], what: &str) -> f64 {
        let at = |end: &str| {
            let line = format!("BOTH {what} {end}");
            let found = lines.iter().find(|(_, l)| l.contains(&line));
            found.unwrap_or_else(|| panic!("no {line:?}")).0
        };
        (at("end") - at("begin")).as_secs_f64()
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let times = args.first().is_some_and(|arg| arg == "--times");
    if times {
        args.remove(0);
    }
    let number = |at: usize, default: u32| match args.get(at) {
        Some(arg) => arg.parse().expect("a number"),
        None => default,
    };
    let [runner, images] = [0, 1].map(|at| PathBuf::from(args.get(at).expect("RUNNER IMAGES ...")));
    let soak = Soak {
        runner,
        images,
        count: AtomicU32::new(0),
    };
    if times {
        // By turns, as a host is not as fast all the time.
        const WHAT: [&str; 4] = ["68k", "ppc", "two", "first"];
        let mut times: [[Vec<f64>; 4]; 2] = Default::default();
        for _ in 0..3 {
            for (times, thread) in times.iter_mut().zip(["off", "on"]) {
                let more = ["--ppc-thread", thread].map(str::to_owned);
                let (lines, _) =
                    (soak.boot(&KINDS[1], &more)).unwrap_or_else(|e| panic!("the two bzip2s: {e}"));
                for (times, what) in times.iter_mut().zip(WHAT) {
                    times.push(Soak::time(&lines, what));
                }
            }
        }
        let least = |times: &[f64]| times.iter().copied().fold(f64::INFINITY, f64::min);
        for (at, what) in WHAT.iter().enumerate() {
            let [off, on] = [0, 1].map(|thread| &times[thread][at]);
            let ratio = least(on) / least(off);
            println!(
                "TIMES {what}: turns {off:.2?} s, thread {on:.2?} s, least to least {ratio:.2}"
            );
        }
        return;
    }
    let (rounds, parallel, first) = (number(2, 1), number(3, 1), number(4, 1));
    let start = Instant::now();
    let expected: Vec<Files> = (KINDS.iter())
        .map(|kind| match kind.work {
            Some(_) => {
                let more: Vec<String> = kind.reference.iter().map(|&arg| arg.into()).collect();
                match soak.boot(kind, &more) {
                    Ok((_, files)) => files,
                    Err(e) => panic!("{} without a thread: {e}", kind.name),
                }
            }
            None => Files::new(),
        })
        .collect();
    let count: Vec<usize> = expected.iter().map(Files::len).collect();
    println!(
        "SOAK files without a thread: {count:?}, {} s",
        start.elapsed().as_secs()
    );
    let (next, failed) = (AtomicU32::new(first), AtomicU32::new(0));
    std::thread::scope(|scope| {
        for _ in 0..parallel {
            scope.spawn(|| loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed - first >= rounds {
                    break;
                }
                failed.fetch_add(soak.round(seed, &expected), Ordering::Relaxed);
            });
        }
    });
    let failed = failed.into_inner();
    println!(
        "SOAK over: {rounds} rounds, {} boots, {failed} BAD, {} s",
        rounds * KINDS.len() as u32,
        start.elapsed().as_secs()
    );
    std::process::exit(i32::from(failed != 0));
}
