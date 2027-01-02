//! Runs the real Kickstart and AROS ROMs mentioned in the Phase 1 task
//! brief, if they happen to be present on this machine. These are user-
//! supplied, non-redistributable images (Kickstart) or large fixtures
//! (AROS) that will not exist on most machines or in CI, so every test
//! here SKIPS (prints a message, returns without asserting) rather than
//! failing when its ROM file is absent.
//!
//! These are not correctness tests -- Phase 1's chipset/CIA implementation
//! is still landing concurrently with this crate -- they exist so a
//! developer with the ROMs on disk can run `cargo test -p machine-hosted
//! -- --ignored --nocapture` and see how far things get without writing a
//! one-off command line by hand every time.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Resolve a fixture this repo may not carry: an environment variable if
/// the caller sets one, otherwise `nondistribution/` at the repo root.
///
/// These used to be absolute paths into a session-scoped temporary
/// directory. That directory eventually disappeared, and because every
/// test here skips when its fixture is missing, they went on reporting
/// success while exercising nothing at all. Resolving relative to
/// `CARGO_MANIFEST_DIR` keeps the fixtures somewhere stable, so absence
/// again means "this machine has no media" rather than "the path rotted".
fn fixture(env_var: &str, name: &str) -> String {
    if let Ok(path) = std::env::var(env_var) {
        return path;
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../nondistribution")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// Kickstart 3.2.2 for the A1200. Cloanto's, so it cannot live in this
/// repo -- see `nondistribution/README.md`.
fn kickstart_a1200() -> String {
    fixture("M68K_TEST_KICKSTART", "A1200.47.115.rom")
}

/// A bootable AmigaOS 3.2.2 HDF (RDB, one `DH0` FFS partition) with
/// Picasso96 installed against the Graffity card, built by `tools/amibake`
/// from licensed media -- see `docs/storage.md` for how it was built and
/// why, like the Kickstart ROM above, it cannot live in this repo.
///
/// One image serves both the planar and the RTG test: they differ only by
/// whether the runner is given `--graphics`, not by their media.
fn hd_image() -> String {
    fixture("M68K_TEST_HDF", "m68k-machine.hdf")
}

/// The `rtgboard` P96 `.card` driver's own patched HDF -- a *different*
/// image from `hd_image()` above (that one is built against the Cirrus/
/// Graffity path). Produced from the same `amibake` base by
/// `scripts/build-rtgboard-card.sh` (builds `Libs/Picasso96/rtgboard.card`
/// from `m68k/rtgboard-card/`) followed by `scripts/patch-rtgboard-hdf.sh`
/// (installs the driver, clones the P96 monitor stub as
/// `Devs/Monitors/rtgboard`, removes the Graffity monitor pair, and writes
/// `Prefs/Env-Archive/Sys/ScreenMode.prefs` steering Workbench to
/// `DisplayID 0x60001102` / 16-bit) -- see `docs/rtgboard-protocol.md`.
fn rtgboard_hd_image() -> String {
    fixture("M68K_TEST_RTG_HDF", "m68k-machine-rtgboard.hdf")
}

/// The `prometheus.library`/PCIProbe patched HDF (ADR 0005 stage 2,
/// `docs/pci-library.md` §6/§8) -- the same `amibake` base as
/// `hd_image()`, patched by `scripts/build-prometheus-library.sh` +
/// `scripts/build-pciprobe.sh` + `scripts/patch-pciprobe-hdf.sh`:
/// installs `Libs/prometheus.library` and `C/PCIProbe`, and prepends
/// `C:PCIProbe` to `S/Startup-Sequence` so a plain unattended boot
/// produces the probe's serial evidence.
fn pciprobe_hd_image() -> String {
    fixture("M68K_TEST_PCIPROBE_HDF", "m68k-machine-pciprobe.hdf")
}

/// What the pcie board-ROM loader (`m68k/pcie-library/pcie-diagrom.s`) must
/// have said on serial. On the ROM path it announces the copy and then
/// reports the library STARTED; on the disk path it must say nothing at all;
/// and none of its other outcomes (declined, already resident elsewhere, bad
/// blob, no memory) may appear on either. Markers are matched whole, with
/// the `pcie.rom: board ROM loader:` prefix, so an unrelated guest line that
/// happens to say "out of memory" cannot trip it.
fn assert_board_rom_loader_outcome(serial_log: &str, from_board_rom: bool) {
    const P: &str = "pcie.rom: board ROM loader: ";
    // The strings below must be the loader's own: if `pcie-diagrom.s` is
    // reworded, a `!contains` on the old text would silently stop checking.
    for outcome in [
        "library copied to RAM and relocated",
        "library started",
        "library declined to start; image freed",
        "a pcie.library is already resident; image freed",
        "blob magic wrong, not loading",
        "out of memory, not loading",
    ] {
        let marker = format!("{P}{outcome}");
        assert!(
            machine_core::pcibridge::DIAG_ROM
                .windows(marker.len())
                .any(|w| w == marker.as_bytes()),
            "{marker:?} is not in the embedded ROM: the test and pcie-diagrom.s have drifted apart"
        );
    }
    for ok in ["library copied to RAM and relocated", "library started"] {
        assert_eq!(
            serial_log.contains(&format!("{P}{ok}")),
            from_board_rom,
            "board-ROM loader marker {ok:?} must appear iff the library came from the ROM:\n{serial_log}"
        );
    }
    for failure in [
        "library declined to start; image freed",
        "a pcie.library is already resident; image freed",
        "blob magic wrong, not loading",
        "out of memory, not loading",
    ] {
        assert!(
            !serial_log.contains(&format!("{P}{failure}")),
            "board-ROM loader reported a failure ({failure}):\n{serial_log}"
        );
    }
}

/// The `pcie.library`/`PCIEProbe` patched HDF (`docs/pcie-library.md`
/// §11) -- the same `amibake` base as `hd_image()`, patched by
/// `scripts/build-pcie-library.sh` + `scripts/patch-pcieprobe-hdf.sh`:
/// installs `Libs/pcie.library`, `Libs/bcmpcie.library` and
/// `C/PCIEProbe`, and prepends `C:PCIEProbe` to `S/Startup-Sequence`.
/// Boot it with `--pcibridge=pcie-disk` (the product-7 card without the
/// board ROM, so the library is loaded from this image); there is no
/// Prometheus code in it.
fn pcieprobe_hd_image() -> String {
    fixture("M68K_TEST_PCIEPROBE_HDF", "m68k-machine-pcieprobe.hdf")
}

/// The ROM form of the same probe image: `scripts/patch-pcieprobe-hdf.sh
/// --rom` installs only `C/PCIEProbe` and prepends it to the startup
/// sequence -- **no library files at all**; the libraries come from the
/// pcibridge board ROM (`--pcibridge=pcie`).
fn pcierom_hd_image() -> String {
    fixture("M68K_TEST_PCIEROM_HDF", "m68k-machine-pcierom.hdf")
}

/// The `DTProbe` image (`docs/devicetree-resource.md`, issue #19):
/// `scripts/patch-dtprobe-hdf.sh` installs only `C/DTProbe` -- no
/// `devicetree.resource` file at all; the resource comes from the dtboard
/// board ROM (`--dtboard`).
fn dtprobe_hd_image() -> String {
    fixture("M68K_TEST_DTPROBE_HDF", "m68k-machine-dtprobe.hdf")
}

/// Emu68's unmodified `ListDeviceTree` listing the whole tree into
/// `SYS:listdt.log` at boot (`scripts/fetch-emu68-listdevicetree.sh` +
/// `scripts/patch-listdt-hdf.sh`; docs/devicetree-resource.md section 7).
fn listdt_hd_image() -> String {
    fixture("M68K_TEST_LISTDT_HDF", "m68k-machine-listdt.hdf")
}

/// `emu68_virtionet_hd_image()`'s ROM form (`scripts/patch-emu68-virtionet-hdf.sh
/// --rom`): their driver and our `VNetTest`, no library files.
fn emu68_virtionet_rom_hd_image() -> String {
    fixture(
        "M68K_TEST_EMU68_VIRTIONET_ROM_HDF",
        "m68k-machine-emu68-virtionet-rom.hdf",
    )
}

/// The unmodified-Emu68-`virtionet.device` image (`docs/pcie-library.md`
/// §11, step 6 of issue #18): `scripts/build-amigaports-drivers.sh` builds
/// their driver into the git-ignored `nondistribution/emu68/`, and
/// `scripts/patch-emu68-virtionet-hdf.sh` installs `pcie.library` +
/// `bcmpcie.library` (ours), `Devs/virtionet.device` (THEIRS) and
/// `C/VNetTest`. No prometheus.library and none of our own driver.
fn emu68_virtionet_hd_image() -> String {
    fixture(
        "M68K_TEST_EMU68_VIRTIONET_HDF",
        "m68k-machine-emu68-virtionet.hdf",
    )
}

/// The `virtionet.device`/`VNetTest` patched HDF (ADR 0005 stage 3,
/// `docs/virtionet.md`) -- the same `amibake` base as `hd_image()`,
/// patched by `scripts/build-prometheus-library.sh` +
/// `scripts/build-virtionet-device.sh` + `scripts/build-vnettest.sh` +
/// `scripts/patch-virtionet-hdf.sh`: installs `Libs/prometheus.library`
/// (if not already present), `Devs/virtionet.device` and `C/VNetTest`,
/// and prepends `C:VNetTest` to `S/Startup-Sequence` so a plain
/// unattended boot produces the driver's and tool's serial evidence.
fn virtionet_hd_image() -> String {
    fixture("M68K_TEST_VIRTIONET_HDF", "m68k-machine-virtionet.hdf")
}

/// The same image, but `VNetTest` runs twice with `Avail FLUSH` between them:
/// `RELOAD=1 scripts/patch-virtionet-hdf.sh`.
fn virtionet_reload_hd_image() -> String {
    fixture(
        "M68K_TEST_VIRTIONET_RELOAD_HDF",
        "m68k-machine-virtionet-reload.hdf",
    )
}

/// The `virtionet.device`/`SanaConform` patched HDF (`docs/virtionet.md`
/// §9's SANA-II conformance gate) -- the same `amibake` base as
/// `hd_image()`, patched by `scripts/patch-sanaconform-hdf.sh`: installs
/// `Libs/prometheus.library` (if not already present), `Devs/
/// virtionet.device`, and `C/SanaConform` (a prebuilt m68k binary from
/// `~/src/sana2loop`, the project owner's own hardware-free SANA-II
/// `loopback.device` project, BSD 2-Clause -- freely copyable/
/// redistributable here, same provenance posture `docs/virtionet.md` §7
/// already records for this driver's own `sana2.h`), and prepends one
/// `C:SanaConform 0 DEVICE virtionet.device CONFIG ONLINE` invocation
/// (redirected to `SYS:sanaconform.log`) to `S/Startup-Sequence`.
/// Deliberately carries no `VNetTest` (see that script's own file-top
/// comment): this image is a clean single-opener conformance gate, not a
/// compose target.
fn sanaconform_hd_image() -> String {
    fixture("M68K_TEST_SANACONFORM_HDF", "m68k-machine-sanaconform.hdf")
}

/// The Phase 3 unattended-boot gate's single composed image
/// (`scripts/patch-unattended-hdf.sh`): it chains `patch-rtgboard-hdf.sh`
/// and `patch-virtionet-hdf.sh` onto the same `amibake` base as the other
/// fixtures above -- so this one HDF carries both the `rtgboard.card` P96
/// driver and the `virtionet.device`/`VNetTest` pair, on the one image --
/// and then prepends one further storage-evidence line above `C:VNetTest`
/// in `S/Startup-Sequence`: `Echo >SYS:unattended-boot.txt
/// "UNATTENDED-BOOT-STORAGE-OK"`. That line is this composed image's own
/// addition, not present on either sibling HDF, and exists so an
/// unattended run leaves positive, guest-written proof that storage itself
/// was writable and read back, rather than relying on "the boot proceeded
/// past `C:VNetTest`" as implicit evidence.
fn unattended_hd_image() -> String {
    fixture("M68K_UNATTENDED_HDF", "m68k-machine-unattended.hdf")
}

/// The CPU benchmark's patched HDF (docs/bus-fast-path-plan.md step 8) --
/// the same `amibake` base as `hd_image()`, patched by
/// `scripts/build-cpubench.sh` + `scripts/patch-cpubench-hdf.sh`: installs
/// `C/CPUBench` (kernels.s's eleven kernels plus the ported CoreMark, see
/// `m68k/cpubench/`) and prepends `Stack 100000` + `C:CPUBench` to
/// `S/Startup-Sequence`, so a plain boot runs it before anything else and
/// narrates every `CPUBENCH ...` line to both stdout and `SER:`.
fn cpubench_hd_image() -> String {
    fixture("M68K_TEST_CPUBENCH_HDF", "m68k-machine-cpubench.hdf")
}

/// Locate `xdftool` (amitools) the same way every `scripts/patch-*-hdf.sh`
/// script does: `$XDFTOOL`, else `xdftool` on `PATH`, else the usual venv/
/// pipx install locations. Used here to extract `SYS:sanaconform.log`
/// from a temp copy of the sanaconform HDF after a boot run -- the guest
/// writes that file, so reading it back is the only way to see
/// `SanaConform`'s own narration (unlike `VNetTest`/`PCIProbe`, which
/// narrate over serial instead).
fn find_xdftool() -> String {
    if let Ok(path) = std::env::var("XDFTOOL") {
        return path;
    }
    if Command::new("xdftool").arg("--help").output().is_ok() {
        return "xdftool".to_string();
    }
    for candidate in [
        concat!(env!("HOME"), "/.local/bin/xdftool"),
        concat!(env!("HOME"), "/src/amitools/.venv/bin/xdftool"),
        concat!(env!("HOME"), "/.venvs/amitools/bin/xdftool"),
    ] {
        if Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    "xdftool".to_string()
}

/// Read one file out of an HDF image with `xdftool -r <hdf> read <path>
/// <out>`, returning its contents as a `String`. Panics with the tool's
/// own stderr on failure -- there is no graceful-skip path here, since by
/// the time this is called the boot run itself already succeeded and the
/// fixture is known present.
fn xdftool_read(hdf: &str, guest_path: &str) -> String {
    String::from_utf8(xdftool_read_bytes(hdf, guest_path))
        .unwrap_or_else(|e| panic!("{hdf}:{guest_path} is not UTF-8: {e}"))
}

/// [`xdftool_read`] for a file a guest tool may have filled with anything
/// (a broken layout makes `ListDeviceTree` print whatever memory it walks
/// into): decoded lossily, so the caller can still show what was written.
fn xdftool_read_lossy(hdf: &str, guest_path: &str) -> String {
    String::from_utf8_lossy(&xdftool_read_bytes(hdf, guest_path)).into_owned()
}

/// The raw bytes of one file in an HDF image.
fn xdftool_read_bytes(hdf: &str, guest_path: &str) -> Vec<u8> {
    // Unique per call, not just per process: tests run in parallel in one
    // process, and two of them read the same guest path from different
    // images. With a shared name one removed the other's file before it
    // was read.
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let xdftool = find_xdftool();
    let out_path = std::env::temp_dir().join(format!(
        "machine-hosted-xdftool-read-{}-{}-{}",
        std::process::id(),
        CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        guest_path.replace(['/', ':'], "_")
    ));
    let output = Command::new(&xdftool)
        .args(["-r", hdf, "read", guest_path, out_path.to_str().unwrap()])
        .output()
        .unwrap_or_else(|e| panic!("spawn {xdftool} -r {hdf} read {guest_path}: {e}"));
    assert!(
        output.status.success(),
        "{xdftool} -r {hdf} read {guest_path} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let contents = std::fs::read(&out_path).unwrap_or_else(|e| panic!("read {out_path:?}: {e}"));
    let _ = std::fs::remove_file(&out_path);
    contents
}

/// Skip the calling test unless every fixture it needs is present, so a
/// clean clone with no licensed media still goes green.
fn have_fixtures(paths: &[&str]) -> bool {
    for path in paths {
        if !Path::new(path).exists() {
            eprintln!("SKIP: {path} not present -- see nondistribution/README.md");
            return false;
        }
    }
    true
}

// Vendored in-repo (assets/aros/PROVENANCE.md) -- freely redistributable,
// so unlike the Kickstart tests below, the AROS tests in this file run
// unconditionally rather than skip-when-absent.
const AROS_MAIN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/aros/aros-amiga-m68k-rom.bin"
);
const AROS_EXT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../assets/aros/aros-amiga-m68k-ext.bin"
);

fn run(args: &[&str]) -> Option<(std::process::ExitStatus, String)> {
    let output = Command::new(env!("CARGO_BIN_EXE_machine-hosted"))
        .args(args)
        .output()
        .expect("spawn machine-hosted");
    Some((
        output.status,
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

/// Decode a PNG file into `(width, height, rgba_bytes)`, for tests that
/// need to look at actual pixels rather than trust `machine-hosted`'s own
/// stdout stats line. Uses the `png` crate already in this package's
/// `[dependencies]` (`screenshot.rs`'s encoder) -- integration tests in
/// `tests/` share the package's ordinary dependencies, so no extra dev-
/// dependency is needed just for this.
fn decode_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = std::fs::File::open(path).unwrap_or_else(|e| panic!("open {path:?}: {e}"));
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().expect("valid PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("known output size")];
    let info = reader.next_frame(&mut buf).expect("valid PNG frame");
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

/// A fresh temp file path for one test's screenshot capture, named after
/// the calling test and the current process ID so parallel `cargo test`
/// runs never collide.
fn screenshot_path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("machine-hosted-{name}-{}.png", std::process::id()))
}

/// The most common RGBA pixel in `rgba` (4-byte chunks). *Not* pixel
/// `(0,0)`: `screenshot.rs`'s `frame_stats` doc comment explains why a
/// first attempt at this used the top-left pixel and got it backwards on
/// a real Kickstart capture -- a since-fixed sprite-rendering bug drew a
/// bogus shape with its corner exactly at `(0,0)` in this machine's
/// DIW-relative coordinates. The dominant colour by pixel count is what
/// "background" actually means here.
fn dominant_pixel(rgba: &[u8]) -> [u8; 4] {
    let mut counts: std::collections::HashMap<[u8; 4], usize> = std::collections::HashMap::new();
    for px in rgba.chunks(4) {
        *counts.entry(px.try_into().unwrap()).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(px, _)| px)
        .expect("non-empty image")
}

/// A program, as a hunk file, that halts the CPU: `ILLEGAL`, with every vector odd. First it maps
/// the ROM overlay, as `RESET` does.
fn halting_program() -> Vec<u8> {
    let code: [u16; 16] = [
        0x2C78, 0x0004, // move.l 4.w,a6
        0x4BFA, 0x0008, // lea super(pc),a5
        0x4EAE, 0xFFE2, // jsr Supervisor(a6)
        0x4E75, // rts
        0x08F9, 0x0000, 0x00BF, 0xE001, // super: bset #0,$bfe001
        0x41FA, 0x0008, // lea table(pc),a0
        0x4E7B, 0x8801, // movec a0,vbr
        0x4AFC, // illegal
    ];
    let longs = (code.len() / 2 + 64) as u32;
    let mut file: Vec<u8> = [0x3F3, 0, 1, 0, 0, longs, 0x3E9, longs]
        .iter()
        .flat_map(|v: &u32| v.to_be_bytes())
        .collect();
    file.extend(code.iter().flat_map(|w| w.to_be_bytes()));
    file.extend((0..64).flat_map(|_| 1u32.to_be_bytes()));
    file.extend(0x3F2u32.to_be_bytes());
    file
}

/// `docs/warm-reset.md`: `C:Reboot` late in a Workbench boot, when SetPatch has moved
/// exec's `ColdReboot` to fast RAM, which goes away under it. The second boot has to
/// find the boards again, or it has no disk to leave its file on. If it is recorded, the CPU
/// then halts: that restart was long ago, and a replay must leave it halted as well.
fn run_warm_reboot(name: &str, options: &[&str]) {
    let (rom, hd) = (kickstart_a1200(), hd_image());
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let temp = |what: &str| {
        let file = format!("machine-hosted-warm-{name}-{}.{what}", std::process::id());
        let path = std::env::temp_dir().join(file);
        path.to_str().unwrap().to_string()
    };
    let (image, startup, serial) = (temp("hdf"), temp("startup"), temp("serial.log"));
    let halt = temp("halt");
    std::fs::write(&halt, halting_program()).expect("write the program");
    let recorded = options.contains(&"--record");
    std::fs::copy(&hd, &image).expect("copy the disk");
    let mut script = xdftool_read_bytes(&hd, "S/User-Startup");
    script.extend_from_slice(b"\nIf EXISTS SYS:rebooted\n  Echo \"BACK AGAIN\" >SYS:second\n");
    if recorded {
        script.extend_from_slice(b"  C:Wait 3\n  SYS:Halt\n");
    }
    script.extend_from_slice(
        b"Else\n  \
          Echo \"x\" >SYS:rebooted\n  C:Wait 1\n  C:Reboot\nEndIf\n",
    );
    std::fs::write(&startup, script).expect("write the script");
    let patched = Command::new(find_xdftool())
        .args([&image, "delete", "S/User-Startup"])
        .args(["+", "write", &startup, "S/User-Startup"])
        .args(["+", "write", &halt, "Halt"])
        .output()
        .expect("spawn xdftool");
    assert!(patched.status.success(), "{patched:?}");

    let mut args = vec!["--rom", &rom, "--hostblk", &image, "--hostblk-writable"];
    args.extend(["--serial-log", &serial]);
    args.extend(["--max-frames", "2500", "--max-instructions", "0"]);
    args.extend(options);
    let (_, stdout) = run(&args).unwrap();
    let log = std::fs::read_to_string(&serial).expect("read the serial log");
    if options.contains(&"--pcibridge=pcie") {
        let starts = log.matches("pcie.library: init entry").count();
        assert_eq!(starts, 2, "one per boot:\n{log}\n{stdout}");
    }
    assert_eq!(xdftool_read(&image, "second").trim(), "BACK AGAIN");
    assert_eq!(stdout.contains("final PC 0x00000001"), recorded, "{stdout}");
    for path in [startup, serial, halt] {
        let _ = std::fs::remove_file(path);
    }
    // The recording, if one was made, is of a disk that had not rebooted yet.
    if let Some(at) = options.iter().position(|o| *o == "--record") {
        let log = Path::new(options[at + 1]);
        let native = WITH_AND_WITHOUT_JIT.iter().map(|jit| ("vp", *jit));
        for (core, jit) in native.chain([("m68k-rs", "off")]) {
            let options = ["--cpu-core", core, "--jit", jit];
            let (ok, stdout) = replay_gate::replay_with(&rom, &hd, log, &options);
            assert!(
                ok && stdout.contains("REPLAY CLEAN"),
                "{core}, --jit {jit}:\n{stdout}"
            );
        }
        let _ = std::fs::remove_file(log);
    }
    let _ = std::fs::remove_file(image);
}

/// Memory changes its places in the middle of a recording, and has to in its replay.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn a_warm_reboot_replays_on_either_core() {
    let log = std::env::temp_dir().join(format!("machine-hosted-warm-{}.rec", std::process::id()));
    let log = log.to_str().unwrap();
    run_warm_reboot("rec", &["--cpu-speed", "fixed", "--record", log]);
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn a_warm_reboot_finds_the_boards_again() {
    run_warm_reboot(
        "vp",
        &[
            "--pcibridge=pcie",
            "--cpu-speed",
            "fixed",
            "--cpu-core",
            "vp",
        ],
    );
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn a_warm_reboot_finds_the_boards_again_max_speed() {
    run_warm_reboot(
        "max",
        &["--pcibridge=pcie", "--cpu-speed", "max", "--cpu-core", "vp"],
    );
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn a_warm_reboot_finds_the_boards_again_on_the_backup_core() {
    run_warm_reboot(
        "rs",
        &[
            "--pcibridge=pcie",
            "--cpu-speed",
            "cycle",
            "--cpu-core",
            "m68k-rs",
        ],
    );
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("PHASE1 HOSTED:"),
        "expected a final status line regardless of how far boot got"
    );
}

/// The Phase 1 investigation this test documents (`docs/combined-
/// roadmap.md` Phase 1 exit criterion): a stock retail Kickstart never
/// writes to `SERDAT`, so `--inspect`'s guest-memory report is the only
/// way to tell "idling because healthy" from "stuck" apart. This asserts
/// the report actually finds a well-formed `ExecBase` and a plausible
/// number of initialised resident modules on the real ROM, not just that
/// the flag doesn't crash the runner.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_introspection_finds_a_healthy_exec_base() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("introspect: ExecBase at"),
        "expected a well-formed ExecBase to be found on a real Kickstart boot"
    );
    assert!(
        !stdout.contains("no plausible ExecBase"),
        "exec should have finished initialising by frame 200"
    );
    // Kickstart 3.2.2's known resident set is large (expansion, exec,
    // graphics, dos, intuition, workbench, ...); a handful would indicate
    // the walk stopped early (offset bug or a genuinely stalled boot).
    assert!(
        stdout.contains("resident modules initialised:"),
        "expected the resident-module count line"
    );
}

/// The `pcibridge` verification this test documents (ADR 0005 stage 1,
/// `docs/pcibridge-protocol.md`): `--pcibridge --inspect` on the same real
/// Kickstart 3.2.2 A1200 ROM the healthy-`ExecBase` test above uses, this
/// time asserting `--inspect`'s `pcibridge state:` section finds a
/// `ConfigDev` `expansion.library` itself created for the board -- the
/// positive evidence that real Kickstart's own AUTOCONFIG code accepted
/// and configured the board, not merely that our own bus answers for it.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_configures_the_pcibridge_board() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
        "--inspect",
        "--pcibridge",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    // Same healthy-boot guard the model test makes, so a broken boot
    // can't pass this test vacuously just because pcibridge's own lines
    // happen to be present.
    assert!(
        stdout.contains("introspect: ExecBase at"),
        "expected a well-formed ExecBase to be found on a real Kickstart boot"
    );
    assert!(
        !stdout.contains("no plausible ExecBase"),
        "exec should have finished initialising by frame 200"
    );

    let placed_line = stdout
        .lines()
        .find(|line| line.contains("pcibridge state: AUTOCONFIG placed the board at"))
        .unwrap_or_else(|| {
            panic!("expected a pcibridge AUTOCONFIG-placed line; full output:\n{stdout}")
        });
    let base_str = placed_line
        .rsplit("at ")
        .next()
        .expect("line contains 'at '");
    let base = u32::from_str_radix(base_str.trim_start_matches("0x"), 16)
        .unwrap_or_else(|e| panic!("parsing base address from {base_str:?}: {e}"));
    assert!(
        base >= 0x1000_0000,
        "AUTOCONFIG should place a Zorro III board at a plausible Zorro III address, got \
         {base:#010x}"
    );

    assert!(
        stdout.contains("ConfigDev found at"),
        "expected the ConfigDev-found line -- evidence Kickstart's expansion.library adopted \
         the pcibridge board; full output:\n{stdout}"
    );
    assert!(
        !stdout.contains("no ConfigDev matched this board's manufacturer/product/address"),
        "a ConfigDev-not-matched line would mean Kickstart did NOT adopt the board; full \
         output:\n{stdout}"
    );
}

/// `docs/pcie-library.md` §9: `--pcibridge=pcie` presents the same card
/// as AUTOCONFIG product 7. The ConfigDev `expansion.library` itself
/// built must carry product 7 -- positive evidence real Kickstart
/// adopted the pcie personality, not just that our bus answers for it.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_configures_the_pcie_personality_as_product_7() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
        "--inspect",
        "--pcibridge=pcie",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("introspect: ExecBase at"),
        "expected a well-formed ExecBase to be found on a real Kickstart boot"
    );
    let cd_line = stdout
        .lines()
        .find(|line| line.contains("ConfigDev found at"))
        .unwrap_or_else(|| {
            panic!("expected Kickstart to adopt the product-7 board; full output:\n{stdout}")
        });
    assert!(
        cd_line.contains("er_Product 7 "),
        "ConfigDev must carry product 7, got: {cd_line}"
    );
    assert!(
        !stdout.contains("no ConfigDev matched this board's manufacturer/product/address"),
        "Kickstart did not adopt the board; full output:\n{stdout}"
    );
}

/// The ROMWack break-in this test documents (`docs/serial-debugging.md`):
/// forcing an illegal-instruction exception opens Kickstart's alert/LED-
/// blink loop, and having DELs wait for its six-poll break-in window
/// (`examples/serial-scripts/romwack-break-in.txt` has the disassembly
/// and the reasoning for eight over one precisely-timed send) reaches
/// the ROM's own `rom-wack` debugger. This is Phase 1's strongest
/// evidence yet that a stock Kickstart *can* narrate over serial -- see
/// the doc's "Phase 1 exit criterion" section for why that is not the
/// same claim as "a healthy, undisturbed boot narrates over serial".
///
/// Runtime on this machine: ~2.2s built `--release`, ~20s under `cargo
/// test`'s debug profile (the interpreter is what's slow, not this
/// test's own bookkeeping) -- bounded either way by `--max-frames 400`,
/// so `--ignored` here is purely about the ROM being a user-supplied,
/// non-redistributable file, the same reason every other test in this
/// file uses it, not about test cost.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_romwack_break_in_reaches_the_debugger() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/serial-scripts/romwack-break-in.txt"
    );
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--trigger-illegal-after-frames",
        "20",
        "--serial-script",
        script,
        "--max-frames",
        "400",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("GUEST | rom-wack"),
        "expected the ROM's own rom-wack debugger banner"
    );
    // A plausible register-dump line, not just the banner text -- this
    // is the same PC/SR/exception-vector shape documented in
    // docs/serial-debugging.md, and pins the illegal-instruction vector
    // (XCPT: 8000002F) so a future chipset/CPU regression that changes
    // which exception actually lands here would fail this assertion
    // rather than pass on banner text alone.
    assert!(
        stdout.contains("XCPT: 8000002F"),
        "expected a register dump for the forced illegal-instruction exception"
    );
}

/// The same ROMWack break-in as
/// `kickstart_3_2_2_a1200_romwack_break_in_reaches_the_debugger` above,
/// but driven over `--serial-tcp` from a real client socket rather than
/// from `--serial-script` -- the sharpest available proof that
/// host->guest bytes genuinely cross the wire this task's brief added,
/// not just that `SerialTcpBridge`'s own unit tests (`crate::serial_tcp`)
/// can talk to themselves over loopback.
///
/// The break-in poll (`docs/serial-debugging.md`) only samples `SERDATR`
/// six times, so hitting it needs a DEL already queued when the guest
/// polls, not sent afterward. Unlike `--serial-script`'s `SEND` (which is
/// paced deliberately, one byte per frame, entirely inside the emulator's
/// own frame-by-frame clock), a byte sent from this test's separate
/// process has to cross real wall-clock time to arrive -- so instead of
/// one precisely-timed send this test does the same thing the script
/// does (`romwack-break-in.txt`'s own comment): send eight as soon as the
/// socket connects, so that they wait in the guest's receive queue well
/// before the break-in poll runs, whenever that is in real time.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_romwack_break_in_reaches_the_debugger_over_tcp() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_machine-hosted"))
        .args([
            "--cpu-speed",
            "cycle",
            "--rom",
            &rom,
            "--trigger-illegal-after-frames",
            "20",
            "--serial-tcp",
            "127.0.0.1:0",
            "--max-frames",
            "500",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn machine-hosted");

    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));

    // `run.rs`'s own diag line for a bound `--serial-tcp` listener:
    // "host  | serial-tcp: listening on 127.0.0.1:<port> -- ...". Read
    // lines until it shows up rather than guessing a port ourselves --
    // `:0` above means the OS chose it.
    let mut addr = None;
    let mut lines = Vec::new();
    for _ in 0..200 {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).expect("read child stdout");
        assert!(
            n > 0,
            "child exited before printing its --serial-tcp address"
        );
        let line = line.trim_end().to_string();
        if let Some(rest) = line.strip_prefix("host  | serial-tcp: listening on ") {
            let addr_str = rest.split(" --").next().unwrap_or(rest).trim();
            addr = Some(addr_str.to_string());
            lines.push(line);
            break;
        }
        lines.push(line);
    }
    let addr = addr.expect("never saw the --serial-tcp listening address in stdout");
    eprintln!("connecting to {addr}");

    let mut client = TcpStream::connect(&addr).expect("connect to --serial-tcp bridge");
    client
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    // As many DELs as `romwack-break-in.txt` sends, and no more: see there.
    client.write_all(&[0x7f; 8]).expect("send DEL");

    // Read the rest of the child's output until it exits (bounded by
    // `--max-frames 500` above regardless of whether the break-in
    // lands), collecting every line for the same assertions the
    // `--serial-script` sibling test makes.
    loop {
        let mut line = String::new();
        match stdout.read_line(&mut line) {
            Ok(0) => break, // EOF: child closed stdout (exiting)
            Ok(_) => lines.push(line.trim_end().to_string()),
            Err(_) => break,
        }
    }
    let status = child.wait().expect("wait for machine-hosted");

    let stdout_text = lines.join("\n");
    eprintln!("exit: {status:?}");
    eprintln!("{stdout_text}");
    assert!(
        stdout_text.contains("GUEST | rom-wack"),
        "expected the ROM's own rom-wack debugger banner, reached over --serial-tcp"
    );
    assert!(
        stdout_text.contains("XCPT: 8000002F"),
        "expected a register dump for the forced illegal-instruction exception"
    );
}

/// Phase 2 regression test (this task's brief): actually drive the
/// stop-gap planar renderer (`crates/machine-core/src/render.rs`,
/// proposal §8.1) from a real ROM and check something meaningful and
/// stable about the result, not just that the runner didn't crash.
///
/// **Corrected finding** (this test originally asserted the opposite --
/// see the git history and `docs/screenshots.md` for the full account).
/// `--inspect`'s `display state` line shows a real, non-zero `COP1LC`
/// (`0x1910`), but `BPLCON0`'s plane-count field is 0 and `BPL1PT` is
/// null: Kickstart has started a copper list but never enabled any
/// bitplane DMA, because this machine has no boot device yet (no MIRAGE
/// storage -- roadmap Phase 3) and `intuition.library` never opens a
/// real screen. A first attempt at this test found what looked like real
/// content -- a mouse pointer followed by ~239 rows of unrelated
/// glyph-like noise -- but that was a renderer bug, not guest output:
/// `draw_sprite0` was reading sprite 0's height from the chipset's
/// `SPR0CTL` register, which this ROM's copper list never writes (real
/// hardware's sprite DMA loads it autonomously from the sprite list in
/// chip RAM instead), so it read back a stale, unrelated value that
/// decoded to a ~255-line sprite instead of the real header's decoded
/// zero-height (disabled) sprite. Fixed in `render.rs`'s `draw_sprite0`
/// (reads the position/control header from `SPR0PT`/`SPR0PT+2` in chip
/// RAM, matching real sprite-DMA fetch semantics) and pinned by
/// `render.rs`'s own
/// `sprite_height_comes_from_the_real_header_in_ram_not_the_stale_ctl_register`
/// unit test.
///
/// **Corrected finding.** This test previously asserted a uniform fill,
/// which was true only because the machine could not yet get this far.
/// Once CIA one-shot timers started on the timer-high write, strap woke
/// and built the real no-boot-media screen, and the renderer learned to
/// follow COPJMP2 into the second copper list where that screen lives.
/// Kickstart now draws its boot picture with no boot device at all: the
/// checkered ball, the Hyperion banner and the floppy graphic, on a
/// 4-plane hires screen. So this asserts drawn content rather than a
/// specific picture -- pixel-exact matching would break on any legitimate
/// palette or layout change.
/// **Gayle IDE's retirement (`docs/device-ledger.md`) restored the fast
/// path this comment used to describe as history.** While Gayle was
/// attached, Kickstart found an IDE port, probed it, and waited out the
/// standard ~30 second (~1500 frame) timeout before concluding there was
/// no drive, so this test's capture frame had to be pushed well past
/// that. With Gayle gone the ID register is open bus again, Kickstart
/// concludes there is no such interface at all, and the screen reappears
/// at essentially the same frame it did before Gayle ever existed
/// (confirmed directly: distinct content is on screen by frame 200).
/// Frame 2500 is kept anyway rather than reverted to 200, for two
/// reasons found while re-verifying this test after Gayle's removal:
/// first, the picture briefly cycles between two close variants (9 vs 6
/// distinct colours) in the first few hundred frames -- plausibly a
/// blinking element in the boot picture -- and only settles for good
/// once idle; second, without an IDE probe's busy-wait spending cycles,
/// Kickstart's post-boot idle loop turns out to cost noticeably more
/// *instructions* per frame than it used to (confirmed: this fixture
/// needed roughly 34,000 instructions/frame before Gayle's removal and
/// roughly 91,000/frame after), so `--max-instructions` below is raised
/// well past the old value to still comfortably clear frame 2500. Frame
/// 2500 is also still clear of `--max-frames`'s own boundary (see the
/// AROS test for why that matters: a capture taken at the run's final
/// frame can observe a register mid-write).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_screenshot_shows_the_boot_screen() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let path = screenshot_path("kickstart");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--max-frames",
        "2600",
        "--max-instructions",
        "400000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "2500",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("screenshot: frame 2500"),
        "expected the capture to actually fire by frame 2500"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        ),
        "screenshots are always the renderer's full worst-case canvas"
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 2000,
        "expected Kickstart's boot picture to be drawn, got {non_background} \
         non-background pixels -- see this test's doc comment"
    );

    let mut colours: std::collections::HashSet<&[u8]> = std::collections::HashSet::new();
    for px in rgba.chunks(4) {
        colours.insert(px);
    }
    assert!(
        colours.len() >= 4,
        "expected a multi-colour picture from a 4-plane screen, got {} distinct colours",
        colours.len()
    );
}

/// The AROS counterpart of the Kickstart test above -- and a **corrected
/// finding** (this test originally asserted a flat fill; see the git
/// history). AROS does reach a real display with no boot device at all:
/// by frame ~400 its `dosboot.resource` has put up the "Waiting for
/// bootable media" screen -- the cat-eyes boot logo on a 4-plane hires
/// interlaced screen programmed through a copper list (`COP2LC` sets the
/// full 16-colour palette, `BPLCON0 = $C204`, `DDFSTRT/STOP = $3C/$D0`,
/// `BPL1MOD/BPL2MOD = $50`, and four bitplane pointers), then parks the
/// whole system in `Wait` -- the same idle state the Copperline oracle
/// shows at its logo (both CPUs stopped at the identical exec idle PC,
/// `$00FE8B88`). The earlier flat-fill reading came from inspecting only
/// the raw `BPLCON0`/`BPL1PT` registers, which the *copper list* (not the
/// CPU) programs each frame.
///
/// So this asserts drawn content, not a specific picture: a healthy
/// capture has the logo palette's many distinct colours and thousands of
/// non-background pixels. Chip-RAM comparison against the Copperline
/// oracle (byte-identical bitplanes up to boot-animation timing) shows
/// the guest populates the frame correctly; the capture's exact pixels
/// additionally depend on the stop-gap renderer's DDF model, so the
/// thresholds here are deliberately loose enough to hold both before and
/// after renderer-side DDF fixes, while still failing hard on the old
/// "nothing drawn at all" reading. `--screenshot-frame 400` stays safely
/// clear of `--max-frames 500`'s boundary (a register can be caught
/// mid-update in the single frame right at that edge -- observed directly
/// while preparing the original test).
#[test]
fn aros_68k_screenshot_shows_boot_screen_content_without_boot_media() {
    assert!(
        Path::new(AROS_MAIN).exists() && Path::new(AROS_EXT).exists(),
        "AROS ROM pair is vendored in-repo (assets/aros/) and must be present"
    );
    let path = screenshot_path("aros");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        AROS_MAIN,
        "--ext-rom",
        AROS_EXT,
        "--max-frames",
        "500",
        "--max-instructions",
        "300000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "400",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("screenshot: frame 400"),
        "expected the capture to actually fire by frame 400"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        )
    );
    let background = dominant_pixel(&rgba);
    let distinct_from_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        distinct_from_background > 2_000,
        "expected the AROS boot-logo screen to draw real content \
         (got {distinct_from_background} non-background pixels) -- see \
         this test's doc comment"
    );
    let distinct_colours = rgba
        .chunks(4)
        .map(|px| <[u8; 4]>::try_from(px).unwrap())
        .collect::<std::collections::HashSet<_>>()
        .len();
    assert!(
        distinct_colours >= 8,
        "expected the boot logo's 16-colour palette to show up as many \
         distinct colours (got {distinct_colours})"
    );
}

/// Phase 3 regression test (this task's brief, `docs/storage.md`): attach
/// the file-backed `BlockDevice` (`crate::hd_image::FileBlockDevice`,
/// wired via `--hostblk`) to `hostblk` unit 0 and drive a real Kickstart
/// all the way through disk boot.
///
/// **This test originally drove the same boot through Gayle's IDE port
/// (`--hd`).** Gayle IDE is now retired (`docs/device-ledger.md`):
/// `hostblk` boots this identical image unaided, byte-identical to the
/// Gayle capture, and was soaked (`docs/hostblk-soak.md`) before the
/// switch. Only the attach flag changed; the assertions below (including
/// the exact non-background pixel count) are unchanged from the Gayle
/// version of this test.
///
/// **What actually happens, confirmed by inspecting the captured PNG
/// (not just pixel-difference counts):** the RDB is read, `DH0:` mounts,
/// FFS loads it, `Startup-Sequence` runs, and Intuition opens a real
/// Workbench screen with a titled window and the `RAM Disk` and `SYS`
/// icons drawn. The whole storage path -- discovery, RDB, partition,
/// filesystem, DOS, Workbench -- has to work to get here.
///
/// This test previously asserted that boot ended at Intuition's "Please
/// insert volume DF0: in any drive" System Request, which an earlier
/// image raised from an `AddBuffers >NIL: DF0: 15` line in its
/// `Startup-Sequence` -- an ordinary line referencing a drive this
/// machine, like a real A1200 with no floppy fitted, does not have.
/// `tools/amibake` no longer emits that line, so the requester is gone
/// and the desktop is reached directly. The assertions below describe the
/// desktop; the requester was never the interesting part, only the
/// furthest point boot happened to reach.
///
/// Frame timing: unlike the no-disk boot-screen test above (stable by
/// frame 2500), a real disk boot keeps Kickstart busy well past the
/// discovery window into actual filesystem and Workbench work. Sweeping
/// `--screenshot-every` while preparing this test found the desktop
/// already fully drawn and pixel-stable from frame 4000 onward (no change
/// at all through 5500); frame 4000 is used here with `--max-frames 4500`
/// for margin clear of the capture boundary (same reasoning as the AROS
/// test's frame-400-of-500 margin).
/// Input reaches Intuition end to end: a scripted double-click on the
/// `LiveWorkbench` icon opens its drawer.
///
/// This exercises what a pointer move alone cannot -- button events, the
/// full-held-state `ie_Qualifier` rule, and `IEQUALIFIER_RELATIVEMOUSE`
/// on synthetic `RAWMOUSE` events, which if omitted makes every click
/// land at the screen's top-left corner regardless of pointer position
/// (`docs/input-protocol.md`). A drawer opening is unambiguous and only
/// reachable through Intuition and Workbench.
///
/// Coordinates are Intuition *screen* coordinates, which are not canvas
/// pixels: this Workbench is hires, so `canvas_x = screen_x / 2 + 128`
/// and `canvas_y = screen_y + 44`, derived by moving the pointer to two
/// known positions and measuring where the sprite landed. The `LiveWorkbench` icon
/// sits at canvas (149, 117), hence screen (42, 73).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn scripted_double_click_on_the_sys_icon_opens_its_drawer() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let script_path =
        std::env::temp_dir().join(format!("machine-hosted-click-{}.input", std::process::id()));
    std::fs::write(
        &script_path,
        "SLEEP 4200\nMOVE 42 73\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\n\
         SLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n",
    )
    .expect("write input script");

    let path = screenshot_path("sys-drawer");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "4510",
        "--max-frames",
        "4650",
        "--max-instructions",
        "600000000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        )
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    // The desktop alone is 13,507 and the desktop plus a parked pointer
    // is 13,564 (both measured). An opened drawer -- its window, title,
    // border and six icons with labels -- measured 15,241. The floor sits
    // well above "the pointer moved but nothing opened", which is exactly
    // the failure this test exists to catch: a click that reaches
    // Intuition but lands in the wrong place still moves the pointer.
    assert!(
        non_background > 14_500,
        "expected the SYS drawer window opened by a scripted double-click,          got {non_background} non-background pixels -- 13,564 would mean the          pointer moved but the click opened nothing; see this test's doc comment"
    );

    let _ = std::fs::remove_file(&script_path);
}

/// End-to-end proof that `CHAR_DOWN`/`CHAR_UP` reach the guest through
/// `MapANSI()` (`docs/input-protocol.md` sec 15, `m68k/input-rom/
/// input-diagrom.s`'s `char_key_down`/`char_key_up`), not just that the
/// driver task stays alive while they're queued.
///
/// Drives the exact click chain `scripted_double_click_on_the_sys_icon_
/// opens_its_drawer` above already proves reaches Intuition -- SYS: ->
/// System -> Shell -- three double-clicks deep, then types `ECHO Hi` with
/// `TYPE` (7 characters, 14 `CHARDOWN`/`CHARUP` events -- comfortably
/// under `input::QUEUE_CAPACITY` (16), so nothing here exercises the
/// overflow path; a `TYPE` string long enough to overflow it was tried
/// while building this driver and silently lost its tail end, which is
/// real but separate behaviour, not this test's concern) and a real
/// (not `TYPE`-synthesised) `KEYDOWN`/`KEYUP 0x44` for Return -- proving
/// the plain `KEY_DOWN`/`KEY_UP` path in the same run, since AmigaDOS's
/// `Echo` only ever runs if that Return keystroke was real.
///
/// System's icon: canvas (213, 128) -> screen (170, 84), measured the
/// same way `scripted_double_click_on_the_sys_icon_opens_its_drawer`'s
/// own doc comment derives the SYS: icon's. Shell's icon, inside the
/// opened System drawer: canvas (224, 152) -> screen (192, 108).
///
/// The floor below is measured, not guessed, the same posture that
/// test's own comment insists on and for the identical reason: a naive
/// "something changed" assertion would also pass on a click that opened
/// the Shell but typed nothing, or opened the wrong window entirely.
/// Measured on this exact script: the Shell open with an empty prompt is
/// 13,925 non-background pixels; with `ECHO Hi` typed, executed, and its
/// `Hi` echoed back on the line under the prompt, it is 14,073. The floor
/// sits between the two, so "opened a shell but nothing was typed" (or a
/// character MapANSI silently failed to invert, leaving a blank line)
/// fails this test exactly as a wrong-window click would fail the SYS:
/// drawer test above.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn scripted_typing_in_a_shell_opened_three_double_clicks_deep_is_echoed() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let script_path =
        std::env::temp_dir().join(format!("machine-hosted-type-{}.input", std::process::id()));
    std::fs::write(
        &script_path,
        "SLEEP 4200\n\
         MOVE 42 73\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n\
         MOVE 170 84\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n\
         MOVE 192 108\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 600\n\
         TYPE \"ECHO Hi\"\nSLEEP 30\nKEYDOWN 0x44\nSLEEP 2\nKEYUP 0x44\nSLEEP 300\n",
    )
    .expect("write input script");

    let path = screenshot_path("shell-type");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "5700",
        "--max-frames",
        "5800",
        "--max-instructions",
        "900000000",
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    // Independent, non-visual confirmation alongside the screenshot below
    // (the same "two ways" posture the pointer-motion work used
    // IntuitionBase->MouseX/MouseY for): every one of the 14 CHARDOWN/
    // CHARUP events plus the Return key actually drained out of the
    // card's own queue, and none were dropped as an overflow.
    assert!(
        stdout.contains("EVENT_COUNT 0  EVENT_OVERFLOW 0"),
        "expected the input card's queue fully drained with no drops by the end of the run: {stdout}"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        )
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 14_000,
        "expected 'ECHO Hi' typed, run, and its 'Hi' echoed in the opened Shell window, \
         got {non_background} non-background pixels -- 13,925 would mean the Shell opened \
         but nothing was typed (or MapANSI silently produced nothing); see this test's doc comment"
    );

    let _ = std::fs::remove_file(&script_path);
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_boots_from_hd_to_the_workbench_desktop() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let hd = hd_image();
    if !have_fixtures(&[&hd]) {
        return;
    }
    let path = screenshot_path("kickstart-hd");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--max-frames",
        "4500",
        "--max-instructions",
        "300000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "4000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("hostblk:") && stdout.contains("read-only"),
        "expected the runner to report attaching the image read-only by default"
    );
    assert!(
        stdout.contains("screenshot: frame 4000"),
        "expected the capture to actually fire by frame 4000"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        ),
        "screenshots are always the renderer's full worst-case canvas"
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    // A specific, meaningful floor rather than "some pixels changed": the
    // Workbench screen's title bar, window border and furniture, and the
    // two icons with their labels account for a stable 13,507
    // non-background pixels on this exact image (see this test's doc
    // comment). Comfortably below that would mean something much smaller
    // than a whole desktop drew -- an empty screen, or a bare backdrop
    // with no window on it.
    assert!(
        non_background > 8_000,
        "expected a drawn Workbench desktop -- title bar, window and the \
         RAM Disk and LiveWorkbench icons -- got {non_background} non-background \
         pixels; see this test's doc comment"
    );

    let mut colours: std::collections::HashSet<&[u8]> = std::collections::HashSet::new();
    for px in rgba.chunks(4) {
        colours.insert(px);
    }
    assert!(
        colours.len() >= 4,
        "expected the desktop's title bar, window borders, gadgets, icons \
         and text to show up as several distinct colours over the \
         Workbench grey, got {} distinct colours",
        colours.len()
    );
}

/// RTG regression test: pins the Workbench desktop Picasso96's Cirrus
/// driver paints once it brings up a real 640x480 8bpp RTG screen on the
/// Graffity card (`--graphics`). Before this test there was no coverage at
/// all of the RTG present path (`render_rtg` in `render.rs`, fed by
/// `Cirrus542x::palette_argb` in `cirrus.rs`), so a future change to
/// either could silently blank the desktop or corrupt its palette and
/// nothing would catch it.
///
/// Structure only, not exact pixels -- window furniture, gadget layout and
/// icon placement are free to change with any legitimate driver or asset
/// change. What must always hold for a healthy RTG Workbench desktop:
/// the driver-programmed mode is exactly 640x480 (`decoded_mode`'s
/// geometry, independent of the planar renderer's fixed
/// `MAX_WIDTH`/`MAX_HEIGHT` canvas the non-`--graphics` tests above use);
/// several distinct colours are on screen (a flat single-colour fill is
/// what a blanked or mis-painted screen looks like); and each screen
/// quadrant has some non-background content, since a real desktop has
/// window furniture and icons spread across it rather than bunched in one
/// corner. Frame 5000 (`--max-frames 5200` for margin) is used because
/// `--graphics` runs need many more instructions to reach a stable
/// desktop than the planar boot screen above, and the default 200M
/// instruction cap stops the run around frame 1427 before the desktop is
/// even drawn -- hence the large `--max-instructions` here.
///
/// **Originally driven through `--hd` (Gayle IDE); switched to
/// `--hostblk` once Gayle retired (`docs/device-ledger.md`)** --
/// confirmed byte-identical to the Gayle capture before the switch.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_rtg_workbench_desktop_is_grey_not_blank_or_corrupt() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let hd = hd_image();
    if !have_fixtures(&[&hd]) {
        return;
    }
    let path = screenshot_path("kickstart-rtg");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--graphics",
        "--max-frames",
        "5200",
        "--max-instructions",
        "3000000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "5000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("screenshot: frame 5000"),
        "expected the capture to actually fire by frame 5000"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (640, 480),
        "an RTG screenshot's dimensions come from the driver-programmed \
         mode, not the planar renderer's MAX_WIDTH/MAX_HEIGHT canvas"
    );

    let background = dominant_pixel(&rgba);
    // Documented hardware behaviour, not this implementation's own
    // assumption: the RAMDAC holds six bits per gun (VGA/Cirrus DAC
    // convention), so a genuine grey background pen has R, G and B
    // already equal *before* the renderer's 6-to-8-bit gun expansion --
    // replicating the top two bits (`palette_argb`'s `expand6`) preserves
    // that equality. A background where the channels differ can only mean
    // a non-grey colour landed in the background palette entry, which is
    // exactly this task's original defect (a hardware-cursor colour write
    // landing in the screen palette instead of the cursor's own table).
    assert_eq!(
        (background[0], background[1]),
        (background[1], background[2]),
        "expected a neutral grey background (equal R/G/B), got {background:?} -- \
         a tinted background means something other than the intended pen \
         landed in the background palette entry"
    );

    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 5_000,
        "expected the desktop's window furniture, gadgets and icons to be \
         drawn, got only {non_background} non-background pixels"
    );

    let mut colours: std::collections::HashSet<&[u8]> = std::collections::HashSet::new();
    for px in rgba.chunks(4) {
        colours.insert(px);
    }
    assert!(
        colours.len() >= 3,
        "expected window furniture, text and icons to show up as several \
         distinct colours over the background, got {} distinct colours",
        colours.len()
    );

    // Each screen quadrant should have some non-background content: a
    // real desktop's furniture and icons spread across the screen rather
    // than clustering in one corner, which is what a partially-drawn or
    // mis-clipped screen would look like.
    let mut quadrant_has_content = [false; 4];
    for (i, px) in rgba.chunks(4).enumerate() {
        if *px == background {
            continue;
        }
        let x = (i as u32) % width;
        let y = (i as u32) / width;
        let qx = usize::from(x >= width / 2);
        let qy = usize::from(y >= height / 2);
        quadrant_has_content[qy * 2 + qx] = true;
    }
    assert!(
        quadrant_has_content.iter().all(|&has| has),
        "expected non-background content in every screen quadrant, got {quadrant_has_content:?}"
    );
}

/// First light for the native `rtgboard` P96 `.card` driver
/// (`m68k/rtgboard-card/`, `docs/rtgboard-protocol.md`) -- the same claim
/// as `kickstart_3_2_2_a1200_rtg_workbench_desktop_is_grey_not_blank_or_
/// corrupt` above, but through a disk-loaded AUTOINIT `.card` driver
/// talking to the native `rtgboard` device (`--rtgboard`), not the
/// built-in Cirrus emulation (`--graphics`). Verified 2026-09-15.
///
/// The fixture is `scripts/patch-rtgboard-hdf.sh`'s output: it installs
/// `Libs/Picasso96/rtgboard.card`, removes `Devs/Picasso96Settings`,
/// clones the P96 monitor stub as `Devs/Monitors/rtgboard` with a
/// `BOARDTYPE=rtgboard` icon, removes the Graffity monitor pair, and writes
/// `Prefs/Env-Archive/Sys/ScreenMode.prefs` steering Workbench to
/// `DisplayID 0x60001102` / 16-bit -- build it with
/// `scripts/build-rtgboard-card.sh` then `scripts/patch-rtgboard-hdf.sh`
/// if `M68K_TEST_RTG_HDF`/`nondistribution/m68k-machine-rtgboard.hdf` is
/// missing.
///
/// `--rtgboard-format rgb565` is not optional set-dressing: the flag
/// defaults to `rgbx8888`, and with the default the board's one-entry
/// catalog holds a format the driver never proposes to `GetCompatible
/// Formats`, so every `SetGC` the driver commits gets rejected (a live
/// instance of the format-catalog coupling `docs/rtgboard-protocol.md`
/// documents). This test asserts the serial log carries no
/// `"committed: REJECTED"` for exactly that reason -- a regression that
/// dropped the flag, or broke the catalog/proposal match some other way,
/// would still produce *a* screenshot (the planar fallback path), just not
/// the right one, which is why the pixel assertions below matter as much
/// as the marker-string ones.
///
/// Two known failure signatures shaped the thresholds here (both observed
/// live while bringing this driver up, not hypothesised):
/// - **`FakeNativeModes` CLUT trap**: without `ScreenMode.prefs` steering,
///   P96 offers Workbench an 8-bit CLUT mode; the driver (which only
///   speaks RGB565) renders 8-bit pen indices and the board scans them
///   back as RGB565, producing a black-dominant, green-tinted screen --
///   measured 21 distinct colours, only 13,637 non-background pixels.
/// - **wrong `DisplayID` / no steering at all**: no `SetGC`/`COMMIT` ever
///   happens and the screenshot is the unrelated 752x576 planar fallback
///   (caught here by the exact `(640, 480)` dimension assert, independent
///   of pixel content).
///
/// The real desktop this test pins measured 640x480, 6 distinct colours,
/// 31,906 non-background pixels, dominant background `[173, 170, 173,
/// 255]` -- mid-grey, but not *exactly* R==G==B: RGB565 packs 5 bits each
/// for R/B and 6 for G, so an 8-bit-per-gun grey that started life as
/// `0xAD` (173) loses its low bit going in and comes back `0xAA` (170) on
/// the 6-bit G channel while R/B round-trip exactly through their 5-bit
/// path -- a quantization artefact of the wire format, not a broken pixel.
/// Floors below sit between the real desktop and the CLUT-broken screen on
/// both axes.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched rtgboard HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_workbench_renders_through_the_rtgboard_card_driver() {
    let rom = kickstart_a1200();
    let hd = rtgboard_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let path = screenshot_path("kickstart-rtgboard");
    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-rtgboard-{}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--rtgboard",
        "640x480",
        "--rtgboard-format",
        "rgb565",
        "--max-frames",
        "5200",
        "--max-instructions",
        "3000000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "5000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("screenshot: frame 5000"),
        "expected the capture to actually fire by frame 5000"
    );

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));
    for marker in [
        "rtgboard: FindCard: board at",
        "rtgboard: InitCard: rtg.library version",
        "rtgboard: SetGC 640x480 committed: APPLIED",
        "rtgboard: SetPanning: offset 0x0 committed: APPLIED",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the driver's serial narration to contain {marker:?}; \
             see this test's doc comment for the full expected chain -- \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("committed: REJECTED"),
        "expected no rejected mode/panning commit -- a REJECTED commit here \
         usually means --rtgboard-format rgb565 was dropped or the catalog/ \
         proposal match broke; see this test's doc comment. serial log:\n{serial_log}"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (640, 480),
        "an RTG screenshot's dimensions come from the driver-programmed \
         mode -- (752, 576) here would mean SetGC never committed and the \
         capture fell back to the planar path; see this test's doc comment"
    );

    let background = dominant_pixel(&rgba);
    // RGB565's 5-bit R/B vs 6-bit G channels mean an exact R==G==B grey
    // does not round-trip losslessly -- see this test's doc comment
    // (measured on this exact fixture: [173, 170, 173, 255]). A tolerance
    // band rather than exact equality still catches the CLUT trap, whose
    // background is black (near-zero, not merely off by a couple of
    // levels) with a green tint from stray pen-index bits.
    let channels = [background[0], background[1], background[2]];
    let max = *channels.iter().max().unwrap();
    let min = *channels.iter().min().unwrap();
    assert!(
        max - min <= 8,
        "expected a neutral-ish grey background (R/G/B within 8 of each \
         other, allowing for RGB565's 5/6/5-bit quantization), got \
         {background:?} -- see this test's doc comment for the CLUT-trap \
         failure mode this guards against"
    );
    assert!(
        (120..200).contains(&background[0]),
        "expected a mid-grey Workbench background, got {background:?} \
         (measured on this exact fixture: [173, 170, 173, 255])"
    );

    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    // Real desktop measured 31,906; the FakeNativeModes/CLUT-broken screen
    // measured 13,637 -- see this test's doc comment. The floor sits well
    // above the broken reading.
    assert!(
        non_background >= 20_000,
        "expected the real Workbench desktop through the rtgboard driver, \
         got {non_background} non-background pixels -- 13,637 would mean \
         the FakeNativeModes/CLUT trap fired instead; see this test's doc \
         comment"
    );

    let mut colours: std::collections::HashSet<&[u8]> = std::collections::HashSet::new();
    for px in rgba.chunks(4) {
        colours.insert(px);
    }
    // Real desktop measured 6 distinct colours; the CLUT-broken screen
    // measured 21 -- see this test's doc comment.
    assert!(
        colours.len() <= 10,
        "expected a clean few-colour Workbench desktop, got {} distinct \
         colours -- the CLUT-broken screen measured 21; see this test's \
         doc comment",
        colours.len()
    );

    let _ = std::fs::remove_file(&serial_log_path);
}

/// Every `(x, y)` in `rgba` (a `width`-wide RGBA8 image) whose pixel is
/// exact `[239, 69, 66, 255]` -- the red body colour of the Workbench
/// pointer P96 soft-renders into rtgboard VRAM (see this test's own doc
/// comment for why that colour, rather than the pointer's cream highlight
/// or black outline, is the discriminant used here).
fn red_pointer_pixels(
    width: u32,
    rgba: &[u8],
    expected_x: u32,
    expected_y: u32,
) -> Vec<(u32, u32)> {
    const RED: [u8; 4] = [239, 69, 66, 255];
    let mut found = Vec::new();
    for (i, px) in rgba.chunks(4).enumerate() {
        if *px == RED {
            let x = (i as u32) % width;
            let y = (i as u32) / width;
            found.push((x, y));
        }
    }
    assert!(
        found.len() >= 20,
        "expected at least 20 red pointer pixels near ({expected_x}, {expected_y}), \
         got {} -- see this test's doc comment (measured: exactly 31 in every capture)",
        found.len()
    );
    for &(x, y) in &found {
        assert!(
            (expected_x..=expected_x + 15).contains(&x)
                && (expected_y..=expected_y + 15).contains(&y),
            "expected every red pointer pixel within a 16x16 box at \
             ({expected_x}, {expected_y}), but found one at ({x}, {y}) -- this is exactly \
             the 'pointer stale-rendered somewhere else too' failure mode this helper \
             exists to catch; see this test's doc comment"
        );
    }
    found
}

/// `docs/rtgboard-protocol.md` §9's named combination: pointer motion and
/// clicks from the native input card working on a real Picasso96 RTG
/// screen driven by `rtgboard.card`, not the planar renderer or the
/// built-in Cirrus emulation. Verified manually 2026-09-15 by the
/// supervisor; every number in this test is measured from that exact run,
/// deterministic across runs except where noted below.
///
/// Why this combination is non-trivial: `rtgboard.card` declines a
/// hardware sprite (it sets `SoftSpriteFlags = RGBFF_R5G6B5` in its
/// `BoardInfo`, telling P96 "render the pointer image into my framebuffer
/// yourself"), so on this driver the mouse pointer only ever appears on
/// screen if P96's own soft-sprite path actually engages and writes real
/// pixels into rtgboard VRAM -- there is no hardware cursor plane to fall
/// back on. Separately, Intuition has to route each click to the window
/// under the pointer using *its own* idea of where the pointer is
/// (`IntuitionBase->MouseX`/`MouseY`, updated by the input driver resolving
/// `IntuitionBase->ActiveScreen` for each `IECLASS_NEWPOINTERPOS`/
/// `IESUBCLASS_PIXEL` event -- `docs/input-protocol.md` §13) -- on an RTG
/// screen this is a different code path from the planar screens the other
/// scripted-click tests in this file exercise. This test is the first to
/// exercise both at once.
///
/// This distinguishes two failure modes that a plain "the drawer opened"
/// or "some pixels changed" assertion would miss:
/// - **(a) no pointer at all**: the `SoftSpriteFlags`/soft-sprite path
///   silently fails to engage (e.g. the driver's declared format doesn't
///   match what P96 tries to render into) -- zero red pixels anywhere on
///   screen, even though clicks might still happen to land correctly.
/// - **(b) pointer renders but clicks land elsewhere**: the soft-sprite
///   pointer follows `MOVE` correctly (proving pointer-motion plumbing
///   alone works) but Intuition's click routing uses stale or wrong
///   coordinates -- the SYS drawer never opens even though the pointer
///   visibly reached the icon.
///
/// Input script and timeline (frames): Workbench on the RTG screen is up
/// well before frame 5100 (the sibling
/// `kickstart_3_2_2_a1200_workbench_renders_through_the_rtgboard_card_
/// driver` test above captures its desktop at frame 5000). `MOVE 100 100`
/// fires at frame 5100; `MOVE 500 380` at 5250; `MOVE 42 73` (the SYS
/// icon -- the same canvas position the planar double-click test above
/// uses, since the icon sits at the same place on this 640x480 desktop)
/// at 5450; the double-click follows at 5460-5466. The SYS drawer window
/// is fully open within ~35 frames of the click (measured directly: it
/// was already open by frame 5450 in an earlier, mistimed run of this
/// scenario), so the third capture at frame 5640 sees it settled.
///
/// `--screenshot-every 220` alongside `--screenshot-frame 5200` produces
/// three captures at frames 5200, 5420 and 5640 (`screenshot.rs`'s
/// `sequence_path`: the base name gets `-NNNNNN` inserted before its
/// extension), landing respectively just after the first move, just after
/// the second move, and just after the double-click has had time to open
/// the drawer.
///
/// Pointer evidence (assertion 6, via [`red_pointer_pixels`]): the
/// Workbench pointer soft-rendered into rtgboard VRAM is 57 pixels on this
/// fixture -- 31 exact `[239, 69, 66, 255]` (red body), 13 exact
/// `[239, 239, 206, 255]` (cream highlight), 13 black -- and red occurs
/// nowhere else on this desktop, making it the discriminant. Measured
/// bounding boxes put the pointer's hotspot (its top-left tip) at exactly
/// the commanded coordinate: capture 1 (100, 100) has all red pixels
/// within x 100..110, y 100..110; capture 2 (500, 380) within x 500..510,
/// y 380..390; capture 3 (42, 73) within x 42..52, y 73..83.
///
/// Click evidence (assertion 7): exact-white (`[255, 255, 255, 255]`) and
/// exact-black (`[0, 0, 0, 255]`) pixel counts on capture 3. The closed
/// desktop measures white 9,093 / black 6,599; with the SYS drawer open
/// (title bar, borders, six drawer icons with labels) measured white
/// 13,181 / black 11,221 in the pinned run and 13,121 / 11,281 in a second
/// run of the same scenario (~60px run-to-run variation, hence the margin
/// below the lower measurement). Floors of white >= 11,000 and
/// black >= 9,500 sit well above the closed-desktop reading and well below
/// both open-drawer readings, so the RELATIVEMOUSE-trap failure mode
/// (`docs/input-protocol.md`: clicks landing at the screen's top-left
/// corner regardless of pointer position) -- pointer moves correctly but
/// the click opens nothing -- fails loudly rather than passing on a
/// "something changed" floor. Capture 1's white count is also asserted
/// below the closed-desktop measurement, as a control showing these floors
/// genuinely discriminate within this same run rather than always passing.
///
/// Also asserted (assertion 3): `MouseX 42  MouseY 73` (two spaces) shows
/// up verbatim in `--inspect`'s stdout narration. On a planar hires
/// screen `docs/input-protocol.md` §13 documents a legacy 2x-on-hires
/// doubling of `MouseY`; this asserts that does NOT happen here -- an RTG
/// screen reads `MouseY` back exactly as requested -- so a regression that
/// started doubling it on RTG screens too would be caught.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched rtgboard HDF on disk; run with --ignored"]
fn scripted_pointer_and_double_click_work_on_the_rtgboard_rtg_screen() {
    let rom = kickstart_a1200();
    let hd = rtgboard_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let script_path = std::env::temp_dir().join(format!(
        "machine-hosted-rtgboard-pointer-{}.input",
        std::process::id()
    ));
    std::fs::write(
        &script_path,
        "SLEEP 5100\n\
         MOVE 100 100\nSLEEP 150\n\
         MOVE 500 380\nSLEEP 200\n\
         MOVE 42 73\nSLEEP 10\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n",
    )
    .expect("write input script");

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-rtgboard-pointer-{}.serial.log",
        std::process::id()
    ));

    let base_path = screenshot_path("rtgboard-pointer");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--rtgboard",
        "640x480",
        "--rtgboard-format",
        "rgb565",
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        base_path.to_str().unwrap(),
        "--screenshot-frame",
        "5200",
        "--screenshot-every",
        "220",
        "--max-frames",
        "5700",
        "--max-instructions",
        "4200000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    // Assertion 1: the last of the three captures actually fired.
    assert!(
        stdout.contains("screenshot: frame 5640"),
        "expected the final --screenshot-every capture to actually fire by frame 5640"
    );

    // Assertion 2: the same driver-narration markers the sibling rtgboard
    // test above pins, plus no rejected commit.
    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));
    for marker in [
        "rtgboard: FindCard: board at",
        "rtgboard: InitCard: rtg.library version",
        "rtgboard: SetGC 640x480 committed: APPLIED",
        "rtgboard: SetPanning: offset 0x0 committed: APPLIED",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the driver's serial narration to contain {marker:?}; \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("committed: REJECTED"),
        "expected no rejected mode/panning commit; serial log:\n{serial_log}"
    );

    // Assertion 3: MouseY reads back un-doubled on this RTG screen -- see
    // this test's doc comment.
    assert!(
        stdout.contains("MouseX 42  MouseY 73"),
        "expected IntuitionBase->MouseX/MouseY to read back exactly (42, 73) \
         on this RTG screen, un-doubled -- see this test's doc comment: {stdout}"
    );

    // Assertion 4: the input card's queue fully drained with nothing
    // dropped as an overflow.
    assert!(
        stdout.contains("EVENT_COUNT 0  EVENT_OVERFLOW 0"),
        "expected the input card's queue fully drained with no drops by the end of the run: {stdout}"
    );

    // Assertion 5: all three captures decode to exactly 640x480.
    let capture1 = base_path.with_file_name(format!(
        "{}-005200.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture2 = base_path.with_file_name(format!(
        "{}-005420.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture3 = base_path.with_file_name(format!(
        "{}-005640.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));

    let (width1, height1, rgba1) = decode_png(&capture1);
    let (width2, height2, rgba2) = decode_png(&capture2);
    let (width3, height3, rgba3) = decode_png(&capture3);
    for (width, height) in [(width1, height1), (width2, height2), (width3, height3)] {
        assert_eq!(
            (width, height),
            (640, 480),
            "an RTG screenshot's dimensions come from the driver-programmed mode"
        );
    }

    // Assertion 6: pointer evidence on all three captures -- see
    // [`red_pointer_pixels`] and this test's doc comment for the measured
    // bounding boxes.
    red_pointer_pixels(width1, &rgba1, 100, 100);
    red_pointer_pixels(width2, &rgba2, 500, 380);
    red_pointer_pixels(width3, &rgba3, 42, 73);

    // Assertion 7: click evidence -- the SYS drawer's white/black
    // furniture on capture 3, plus capture 1 as a closed-desktop control.
    // See this test's doc comment for the measured floors and margins.
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let white3 = rgba3.chunks(4).filter(|px| *px == WHITE).count();
    let black3 = rgba3.chunks(4).filter(|px| *px == BLACK).count();
    assert!(
        white3 >= 11_000,
        "expected the SYS drawer's white furniture on capture 3, got {white3} \
         white pixels -- 9,093 would mean the closed desktop (click opened \
         nothing); see this test's doc comment"
    );
    assert!(
        black3 >= 9_500,
        "expected the SYS drawer's black furniture/text on capture 3, got \
         {black3} black pixels -- 6,599 would mean the closed desktop (click \
         opened nothing); see this test's doc comment"
    );

    let white1 = rgba1.chunks(4).filter(|px| *px == WHITE).count();
    assert!(
        white1 < 11_000,
        "expected capture 1's closed-desktop white count (measured 9,093) to \
         sit below the open-drawer floor used above, as a control showing \
         that floor genuinely discriminates within this same run -- got \
         {white1}"
    );

    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&serial_log_path);
}

/// ADR 0005 stage 2's end-to-end evidence (`docs/pci-library.md` §6/§7):
/// real Kickstart 3.2.2 boots the PCIProbe-patched HDF with `--pcibridge`
/// attached, `S/Startup-Sequence`'s prepended `C:PCIProbe` runs the probe
/// as real 68k code against `LIBS:prometheus.library`, and the serial log
/// carries the whole chain -- library init (protocol version 2 confirmed,
/// both topology functions enumerated, BAR0 assigned), the seven
/// byte-order assertions a tidied or wrong-endian presentation would fail
/// with different concrete values (`docs/pci-library.md` §3), the BAR/
/// address-translation cross-checks, the aperture master-abort read, the
/// DMA identity check, and an INTA assertion observed through a real INT2
/// dispatch into a `Prm_AddIntServer`-installed server (the INTX_TEST
/// harness poke, still exercised here even though stage 3 has since
/// landed the virtio-net function's own logic -- said plainly in
/// `docs/pci-library.md` §6).
///
/// BAR consistency is asserted from both sides: the guest's own
/// `PCIPROBE bar0:` line carries the PCI address the library assigned and
/// wrote, `--inspect`'s host-side pcibridge section reads the same BAR
/// back through the backend (what the device itself latched), and the two
/// must agree -- plus sit inside the policy region below the Zorro III
/// window (`$20000000..$20800000`, `docs/pci-library.md` §2).
///
/// **Amended for stage 3** (`docs/pci-library.md` §6, `docs/virtionet.md`):
/// now that the virtio-net function's own logic lives behind BAR0, the
/// master-abort read no longer targets `memaddr0` itself (that address
/// now has live registers behind it) but `memaddr0 + memsize0`, derived
/// from the probed BAR values -- still comfortably inside the banked
/// aperture and still unclaimed. A new check follows it: the MAC read
/// back through the aperture at `BAR0+$3000`, compared against the
/// device's own identity -- positive evidence this probe is talking to
/// the actual device, not just a board with the right config-space IDs.
///
/// Measured on this exact fixture (2026-09-15, first run): the probe
/// completes well within 3000 frames, guest and host both report BAR0 at
/// `$20000000`, and the INT2 server observes exactly count 1.
fn run_pciprobe(host: bool) {
    let rom = kickstart_a1200();
    let hd = pciprobe_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-pciprobe-{}-{host}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--pcibridge",
        if host {
            "--pcibridge-layout=host"
        } else {
            "--pcibridge-layout=legacy"
        },
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    // The library's own init narration, then the probe's checks. Every
    // marker here is positive evidence; the list follows the serial
    // order the probe emits (docs/pci-library.md §6).
    for marker in [
        "prometheus.library: LibInit: board at ",
        "PCIB_VERSION 2 confirmed",
        "prometheus.library: found 1AF4:1041 at 00:01.0",
        if host {
            "prometheus.library: 00:01.0 BAR0 kept at PCI $00000000:80000000 size $004000"
        } else {
            "prometheus.library: 00:01.0 BAR0 -> PCI $20000000 size $004000"
        },
        "prometheus.library: LibInit complete",
        "PCIPROBE openlibrary: PASS",
        "PCIPROBE byteorder cfglong@0: expected $10411AF4 got $10411AF4 PASS",
        "PCIPROBE byteorder cfgword@0 (vendor): expected $00001AF4 got $00001AF4 PASS",
        "PCIPROBE byteorder cfgword@2 (device): expected $00001041 got $00001041 PASS",
        "PCIPROBE byteorder cfgbyte@3: expected $00000010 got $00000010 PASS",
        "PCIPROBE command reads as bus master: expected $00000004 got $00000004 PASS",
        // The host's firmware leaves it off, and the library may not say
        // otherwise to a driver that has the board.
        if host {
            "PCIPROBE command, claimed: bus master bit $0000"
        } else {
            "PCIPROBE command, claimed: bus master bit $0004"
        },
        "PCIPROBE command, given back: reads as bus master: expected $00000004 got $00000004 PASS",
        "PCIPROBE bar0 pci range: PASS",
        "PCIPROBE aperture read (master-abort): expected $FFFFFFFF got $FFFFFFFF PASS",
        "PCIPROBE bar0 device mac: expected 02:6D:36:4B:00:01 got 02:6D:36:4B:00:01 PASS",
        if host {
            "PCIPROBE dma physaddr by the host's table:"
        } else {
            "PCIPROBE dma physaddr identity:"
        },
        "PCIPROBE dma virtaddr round trip:",
        "PCIPROBE command: memory, master, no INTx Disable: expected $00000006 got $00000006 PASS",
        "PCIPROBE intx: observed INTA via INT2 (count 1)",
        "PCIPROBE result: ALL PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- \
             serial log:\n{serial_log}"
        );
    }
    // The single-verdict discipline's other half: no individual check
    // printed FAIL. (Every probe failure line carries the literal word
    // FAIL; "ALL PASS" above alone would not catch a probe whose
    // verdict logic broke.)
    assert!(
        !serial_log.contains(" FAIL"),
        "expected no failing probe check anywhere in the serial log:\n{serial_log}"
    );

    // BAR consistency from both sides (docs/pci-library.md §6): the
    // guest's own bar0 line vs. what --inspect read back from the
    // device through the backend.
    let guest_pci = serial_log
        .lines()
        .find_map(|line| {
            let rest = line.split("PCIPROBE bar0: cpu $").nth(1)?;
            rest.split("pci $").nth(1)?.split_whitespace().next()
        })
        .expect("the probe's 'PCIPROBE bar0:' line with a pci $ field");
    let guest_pci = u32::from_str_radix(guest_pci, 16).expect("parse the guest's BAR0 PCI address");

    let host_pci = stdout
        .lines()
        .find_map(|line| {
            line.contains("virtio-net stub (00:01.0) BAR0 raw")
                .then(|| line.split("PCI address 0x").nth(1))?
                .and_then(|rest| rest.split_whitespace().next())
        })
        .expect("--inspect's pcibridge BAR0 cross-check line");
    let host_pci = u32::from_str_radix(host_pci, 16).expect("parse the host's BAR0 PCI address");

    assert_eq!(
        guest_pci, host_pci,
        "guest-reported and host-introspected BAR0 PCI addresses must agree"
    );
    let region = if host {
        0x8000_0000..0x8100_0000 // cli.rs, HOST_LAYOUT_WINDOW_BASE and _LEN
    } else {
        0x2000_0000..0x2080_0000
    };
    assert!(
        region.contains(&guest_pci),
        "BAR0 must sit inside the region its placer has (docs/pci-library.md §2, §2a), \
         got {guest_pci:#010x}"
    );

    let _ = std::fs::remove_file(&serial_log_path);
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pciprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pciprobe_proves_the_prometheus_library_api() {
    run_pciprobe(false);
}

/// The same library and probe on a bus like a real host's: firmware's BARs stay, and a
/// device's address for RAM is not the guest's (docs/pci-library.md §2a).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pciprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_prometheus_library_follows_a_host_layout() {
    run_pciprobe(true);
}

/// `docs/pcie-library.md` §11: real Kickstart 3.2.2 boots a pcie-
/// personality image (`--pcibridge=pcie-disk` with the library on the image,
/// `--pcibridge=pcie` with it coming from the board ROM); `pcie.library` (built with
/// the AmigaDev 16.2 rc27 GCC) finds its product-7 board, enumerates the
/// virtual bus, and `PCIEProbe` exercises the public API: both library
/// names, LE-correct config values (the opposite of prometheus.library's
/// swapped presentation), BAR/region/translation, the LE-correcting port
/// I/O, DMA, ownership, hostile calls, and real INT2 dispatch with
/// mask/unmask through both the vector API and the legacy calls.
///
/// Positive evidence only: every library init marker, the probe's
/// `ALL PASS`, no ` FAIL` anywhere, and **no Prometheus code in the
/// boot**. The guest's BAR0 PCI address is cross-checked against
/// `--inspect`'s host-side read of what the device latched.
fn run_pcieprobe(pcibridge_arg: &str, hd: &str, from_board_rom: bool, layout: &str, msix: bool) {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom, hd]) {
        return;
    }

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-pcieprobe-{}-{}-{layout}-{msix}.serial.log",
        std::process::id(),
        if from_board_rom { "rom" } else { "disk" }
    ));
    let layout_arg = format!("--pcibridge-layout={layout}");
    let host = layout == "host";

    let mut args = vec![
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        hd,
        pcibridge_arg,
        &layout_arg,
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ];
    if msix {
        args.push("--pcibridge-msix");
    }
    let (status, stdout) = run(&args).unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    for marker in [
        "pcie.library: board at ",
        "PCIB_VERSION 2 confirmed",
        "pcie.library: found 1AF4:1041 at 00:01.0",
        "pcie.library: init complete (pcie.library + bcmpcie.library)",
        "PCIEPROBE openlibrary: PASS",
        "PCIEPROBE openlibrary alias: PASS",
        "PCIEPROBE vector table length (NegSize 378..380): expected $00000001 got $00000001 PASS",
        "PCIEPROBE config long@0: expected $10411AF4 got $10411AF4 PASS",
        "PCIEPROBE config word@0 (vendor): expected $00001AF4 got $00001AF4 PASS",
        "PCIEPROBE config word@2 (device): expected $00001041 got $00001041 PASS",
        "PCIEPROBE ext config long@0x100 (no ext caps): expected $00000000 got $00000000 PASS",
        "PCIEPROBE ObtainPCIRegion whole BAR:",
        "PCIEPROBE aperture long (master-abort): expected $FFFFFFFF got $FFFFFFFF PASS",
        "PCIEPROBE bar0 device mac: expected 02:6D:36:4B:00:01 got 02:6D:36:4B:00:01 PASS",
        "PCIEPROBE pci_inl swaps (LE-corrected): expected $4B366D02 got $4B366D02 PASS",
        "PCIEPROBE dma physic->logic round trip:",
        "PCIEPROBE server called via INT2 (count): expected $00000001 got $00000001 PASS",
        "PCIEPROBE no dispatch while masked: expected $00000001 got $00000001 PASS",
        "PCIEPROBE dispatch after unmask (count): expected $00000002 got $00000002 PASS",
        "PCIEPROBE INTX_ENABLE, masked before the server: expected $00000000 got $00000000 PASS",
        "PCIEPROBE INTX_ENABLE, then unmasked: expected $00000001 got $00000001 PASS",
        "PCIEPROBE legacy server called via INT2 (count): expected $00000001 got $00000001 PASS",
        "PCIEPROBE intx: observed INTA via INT2 through both interfaces",
        "PCIEPROBE result: ALL PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- \
             serial log:\n{serial_log}"
        );
    }
    let message_markers: &[&str] = if msix {
        &[
            "pcie.library: the host takes MSI and MSI-X",
            "PCIEPROBE vector type MSI-X: expected $00000004 got $00000004 PASS",
            "PCIEPROBE message served (vector): expected $00000002 got $00000002 PASS",
            "PCIEPROBE a message during its server is not lost: expected $00000004 got $00000004 PASS",
            "PCIEPROBE a masked message waits: expected $00000004 got $00000004 PASS",
            "PCIEPROBE and comes after unmask: expected $00000005 got $00000005 PASS",
            "PCIEPROBE freed: no message: expected $00000005 got $00000005 PASS",
            if from_board_rom {
                "PCIEPROBE the board's ROM: not expunged: expected $00000001 got $00000001 PASS"
            } else {
                "PCIEPROBE expunged: it can be started again: expected $00000001 got $00000001 PASS"
            },
        ]
    } else {
        &["PCIEPROBE messages: this host takes none"]
    };
    for marker in message_markers {
        assert!(serial_log.contains(marker), "{marker:?}:\n{serial_log}");
    }
    // `SLICES` and `DIRECT` are the card's own, on every host.
    let features = 0x88 | if host { 0x07 } else { 0 } | if msix { 0x10 } else { 0 };
    // What the host layout looks like from inside the guest, and that the
    // library followed it (the markers differ by layout; both are positive
    // evidence of WHICH policy was applied).
    if host {
        for marker in [
            &format!("PCIEPROBE host: features ${features:02X} window [$80000000,$81000000) dma regions 2 (BARs preassigned)"),
            "pcie.library: policy: BARs preassigned by the host, window $80000000+$01000000, DMA map 2 region(s), aperture sliced",
            "pcie.library:   RAM $00000000+$00200000 -> bus $00000000:10000000",
            "pcie.library: 00:01.0 BAR0 kept at PCI $00000000:80000000 size $004000 (firmware)",
            "pcie.library: aperture slice 0 to 0 -> PCI $00000000:80000000",
            "PCIEPROBE mapped host: bus address differs from the guest address: expected $00000001 got $00000001 PASS",
            "PCIEPROBE mapped host: the guest address is not also a bus address of RAM: expected $00000000 got $00000000 PASS",
        ] {
            assert!(
                serial_log.contains(marker),
                "host layout: expected {marker:?} -- serial log:\n{serial_log}"
            );
        }
    } else {
        for marker in [
            &format!("PCIEPROBE host: features ${features:02X} window [$20000000,$20800000) dma regions 0 (legacy host)"),
            "pcie.library: policy: legacy fixed BAR region, window $20000000+$00800000, DMA map 0 region(s), aperture sliced",
            "pcie.library: 00:01.0 BAR0 -> PCI $20000000 size $004000",
            "pcie.library: aperture slice 0 to 0 -> PCI $00000000:20000000",
        ] {
            assert!(
                serial_log.contains(marker),
                "legacy layout: expected {marker:?} -- serial log:\n{serial_log}"
            );
        }
    }
    assert!(
        serial_log.lines().any(|l| l
            .contains("PCIEPROBE dma logic->physic (vs the host's table):")
            && l.ends_with("PASS")),
        "the library's DMA translation must match the host's own table:\n{serial_log}"
    );
    assert!(
        !serial_log.contains(" FAIL"),
        "expected no failing probe check anywhere in the serial log:\n{serial_log}"
    );
    assert_board_rom_loader_outcome(&serial_log, from_board_rom);
    // The pcie image carries no Prometheus code; nothing may name it.
    assert!(
        !serial_log.to_lowercase().contains("prometheus"),
        "no Prometheus code may run in a pcie-personality boot:\n{serial_log}"
    );

    let guest_pci = serial_log
        .lines()
        .find_map(|line| {
            let rest = line.split("PCIEPROBE bar0: cpu $").nth(1)?;
            rest.split("pci $").nth(1)?.split_whitespace().next()
        })
        .expect("the probe's 'PCIEPROBE bar0:' line with a pci $ field");
    let guest_pci = u32::from_str_radix(guest_pci, 16).expect("parse the guest's BAR0 PCI address");

    let host_pci = stdout
        .lines()
        .find_map(|line| {
            line.contains("virtio-net stub (00:01.0) BAR0 raw")
                .then(|| line.split("PCI address 0x").nth(1))?
                .and_then(|rest| rest.split_whitespace().next())
        })
        .expect("--inspect's pcibridge BAR0 cross-check line");
    let host_pci = u32::from_str_radix(host_pci, 16).expect("parse the host's BAR0 PCI address");

    assert_eq!(
        guest_pci, host_pci,
        "guest-reported and host-introspected BAR0 PCI addresses must agree"
    );
    let window = if host {
        0x8000_0000..0x8100_0000
    } else {
        0x2000_0000..0x2080_0000
    };
    assert!(
        window.contains(&guest_pci),
        "BAR0 must sit inside the {layout} layout's window, got {guest_pci:#010x}"
    );

    let _ = std::fs::remove_file(&serial_log_path);
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pcieprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pcieprobe_proves_the_pcie_library_api() {
    // DISK form: product 7 without a board ROM, LIBS:pcie.library loaded.
    run_pcieprobe(
        "--pcibridge=pcie-disk",
        &pcieprobe_hd_image(),
        false,
        "legacy",
        false,
    );
}

/// `docs/pcie-library.md` §10, step 5: the library arrives from the
/// pcibridge **board ROM** on an image that carries no library files. The
/// DiagArea's in-place loader copies the relocatable blob to RAM, applies
/// its relocations and starts the library before DOS; the very same probe
/// then passes every check.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pcierom HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pcie_board_rom_makes_the_library_resident_with_no_files() {
    run_pcieprobe(
        "--pcibridge=pcie",
        &pcierom_hd_image(),
        true,
        "legacy",
        false,
    );
}

/// ADR 0005 stage 3's first-packet proof (`docs/virtionet.md`): boot real
/// Kickstart 3.2.2 with the `virtionet`-patched HDF and `--pcibridge`
/// (the harness `NetBackend`, `crate::netharness`, is wired in
/// unconditionally whenever `pcibridge` is attached -- there is no
/// separate flag for it, see `run.rs`'s own comment on
/// `pcibridge_net_backend`). This is positive, end-to-end evidence for
/// every piece of stage 3's own brief: the driver's DevInit chain, one
/// transmitted frame whose exact bytes the host recorded, the device's
/// own INTx firing (the one-shot ISR marker -- not stage 2's INTX_TEST
/// harness poke), and a completed `CMD_READ` carrying this harness's
/// fixed echo-reply payload.
///
/// Measured on this exact fixture (2026-09-15, first run): the whole
/// chain -- DevInit, one transmit, the ISR marker, and the completed
/// `CMD_READ` -- lands well within 3000 frames.
fn run_virtionet(host: bool) {
    let rom = kickstart_a1200();
    let hd = virtionet_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-virtionet-{}-{host}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--pcibridge",
        if host {
            "--pcibridge-layout=host"
        } else {
            "--pcibridge-layout=legacy"
        },
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    // Every marker here is positive evidence, in the serial order the
    // driver/tool emit (docs/virtionet.md's Verification section).
    for marker in [
        "VNETDEV: DevInit entry",
        "VNETDEV: DevInit: capabilities common ",
        "VNETDEV: DevInit: features negotiated (VERSION_1, NET_F_MAC)",
        "VNETDEV: DevInit: MAC 02:6D:36:4B:00:01",
        "VNETDEV: DevInit complete, DRIVER_OK set",
        "VNETTEST opendevice: PASS",
        "VNETTEST tx frame: dst FF:FF:FF:FF:FF:FF ethertype $88B5 payload \"M68KVNET-TX-0001\" (16 bytes)",
        "VNETDEV: isr: first queue interrupt observed (device INTx via INT2)",
        "VNETTEST cmd_read: PASS received frame ethertype $88B5 payload \"M68KVNET-RX-REPLY-0001\" (22 bytes)",
        "VNETTEST result: ALL PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- \
             serial log:\n{serial_log}"
        );
    }
    // The single-verdict discipline's other half (same reasoning as the
    // pciprobe test above): no individual check anywhere printed FAIL.
    assert!(
        !serial_log.contains(" FAIL"),
        "expected no failing check anywhere in the serial log:\n{serial_log}"
    );

    // The host side: `--inspect`'s net-harness report shows exactly one
    // transmitted frame, and its bytes are the exact 60-byte frame
    // `m68k/vnettest` sends (dst broadcast, src the device's own MAC,
    // ethertype $88B5, "M68KVNET-TX-0001", zero-padded to the Ethernet
    // minimum -- the driver's own padding, not this test's).
    let expected_frame_hex = "ff ff ff ff ff ff 02 6d 36 4b 00 01 88 b5 4d 36 \
        38 4b 56 4e 45 54 2d 54 58 2d 30 30 30 31 00 00 00 00 00 00 00 00 00 \
        00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00";
    assert!(
        stdout.contains("pcibridge net harness: 1 frame(s) transmitted by the guest"),
        "expected --inspect to report exactly one transmitted frame:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("frame 0: 60 byte(s): {expected_frame_hex}")),
        "expected the recorded frame's exact bytes:\n{stdout}"
    );

    let _ = std::fs::remove_file(&serial_log_path);
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched virtionet HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_virtionet_first_packet_round_trip() {
    run_virtionet(false);
}

/// Our driver on such a bus: the frame only gets through if every ring and buffer
/// address was translated.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched virtionet HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_virtionet_device_runs_on_a_host_layout() {
    run_virtionet(true);
}

/// A memory flush sends the driver and `prometheus.library` away, and both must come
/// back: the driver stops its card before it gives up the buffers, and the library
/// gives back its board, without which it would not find one again.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched virtionet HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_virtionet_device_survives_a_memory_flush() {
    let rom = kickstart_a1200();
    let hd = virtionet_reload_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let log = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-virtionet-reload-{}.serial.log",
        std::process::id()
    ));
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--pcibridge",
        "--pcibridge-layout=host",
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        log.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}\n{stdout}");
    let serial = std::fs::read_to_string(&log).unwrap_or_else(|e| panic!("read {log:?}: {e}"));
    for marker in [
        "prometheus.library: LibInit complete",
        "VNETTEST opendevice: PASS",
        "VNETTEST s2_broadcast: expected $00000000 got $00000000 PASS",
        "VNETTEST result: ALL PASS",
    ] {
        assert_eq!(
            serial.matches(marker).count(),
            2,
            "{marker:?} must come once before the flush and once after:\n{serial}"
        );
    }
    assert!(!serial.contains(" FAIL"), "{serial}");
    assert!(
        stdout.contains("pcibridge net harness: 2 frame(s) transmitted by the guest"),
        "{stdout}"
    );
    let _ = std::fs::remove_file(&log);
}

/// Step 6 of issue #18, the real compatibility proof: Emu68's own,
/// unmodified `virtionet.device` (built from their source, never
/// modified, not part of this repository) runs against **our**
/// `pcie.library` on real Kickstart 3.2.2 (library from `LIBS:` with
/// `--pcibridge=pcie-disk`, or from the board ROM with `--pcibridge=pcie`) and
/// completes a full SANA-II round trip through the virtio-net device
/// model: it opens `pcie.library`, finds the function, maps its BARs via
/// `GetBoardAttrs`/`pci_logic_to_physic_addr`/`ObtainPCIRegion`,
/// negotiates virtio over LE-corrected `pci_in*/pci_out*`, allocates DMA
/// with `AllocateDMAMemoryForBoard`, takes INTx through
/// `AllocIntVectors`/`AddIntVectorServer`, transmits a frame the host
/// records byte-exactly, and receives the harness's reply.
///
/// Positive evidence only: our library's init markers, `VNetTest`'s own
/// verdicts, the exact recorded frame, no ` FAIL`, no Prometheus code.
/// (`VNetTest` reads with an explicit packet type: SANA-II has no
/// wildcard, which this driver -- correctly -- enforces.)
fn run_emu68_virtionet(
    pcibridge_arg: &str,
    hd: &str,
    from_board_rom: bool,
    layout: &str,
    msix: bool,
) {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom, hd]) {
        return;
    }

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-emu68-virtionet-{}-{}-{layout}-{msix}.serial.log",
        std::process::id(),
        if from_board_rom { "rom" } else { "disk" }
    ));
    let layout_arg = format!("--pcibridge-layout={layout}");

    let mut args = vec![
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        hd,
        pcibridge_arg,
        &layout_arg,
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ];
    if msix {
        args.push("--pcibridge-msix");
    }
    let (status, stdout) = run(&args).unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    for marker in [
        "pcie.library: found 1AF4:1041 at 00:01.0",
        "pcie.library: init complete (pcie.library + bcmpcie.library)",
        "VNETTEST opendevice: PASS virtionet.device unit 0 opened",
        "VNETTEST station address: 02:6D:36:4B:00:01",
        "VNETTEST online: expected $00000000 got $00000000 PASS",
        "VNETTEST s2_broadcast: expected $00000000 got $00000000 PASS",
        "VNETTEST tx frame: dst FF:FF:FF:FF:FF:FF ethertype $88B5 payload \"M68KVNET-TX-0001\" (16 bytes)",
        "VNETTEST cmd_read: PASS received frame ethertype $88B5 payload \"M68KVNET-RX-REPLY-0001\" (22 bytes)",
        "VNETTEST result: ALL PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- \
             serial log:\n{serial_log}"
        );
    }
    if layout == "host" {
        // This driver's DMA goes through the library's translation to
        // device-visible bus addresses that are NOT the guest's: the frame
        // round trip below is only possible if every ring and buffer
        // address it gave the device was translated correctly.
        assert!(
            serial_log.contains("pcie.library: policy: BARs preassigned by the host"),
            "host layout not applied:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains(" FAIL"),
        "expected no failing check anywhere in the serial log:\n{serial_log}"
    );
    assert_board_rom_loader_outcome(&serial_log, from_board_rom);
    // Not our driver and not Prometheus: nothing of either may be named.
    assert!(
        !serial_log.to_lowercase().contains("prometheus") && !serial_log.contains("VNETDEV"),
        "neither prometheus.library nor our own virtionet driver may run here:\n{serial_log}"
    );

    let expected_frame_hex = "ff ff ff ff ff ff 02 6d 36 4b 00 01 88 b5 4d 36 \
        38 4b 56 4e 45 54 2d 54 58 2d 30 30 30 31 00 00 00 00 00 00 00 00 00 \
        00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00";
    assert!(
        stdout.contains("pcibridge net harness: 1 frame(s) transmitted by the guest"),
        "expected --inspect to report exactly one transmitted frame:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("frame 0: 60 byte(s): {expected_frame_hex}")),
        "expected the recorded frame's exact bytes:\n{stdout}"
    );
    // One frame out and one in: a message for each with MSI-X, which the
    // driver asks for by itself, and INTx without.
    let messages = if msix { 2 } else { 0 };
    assert!(
        stdout.contains(&format!("pcibridge messages: {messages} received, 0 guest")),
        "expected {messages} message interrupt(s):\n{stdout}"
    );

    let _ = std::fs::remove_file(&serial_log_path);
}

/// `docs/pcie-library.md` section 8.5: MSI-X through the library's API, on the
/// disk form and a legacy host.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pcieprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pcieprobe_proves_msix() {
    run_pcieprobe(
        "--pcibridge=pcie-disk",
        &pcieprobe_hd_image(),
        false,
        "legacy",
        true,
    );
}

/// The same from the board ROM, on a host that placed the BARs.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pcierom HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pcie_board_rom_proves_msix_on_a_host_layout() {
    run_pcieprobe("--pcibridge=pcie", &pcierom_hd_image(), true, "host", true);
}

/// The card's own messages: Emu68's unmodified driver prefers MSI-X, and gets it.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched emu68-virtionet HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_emu68_virtionet_device_uses_msix() {
    run_emu68_virtionet(
        "--pcibridge=pcie-disk",
        &emu68_virtionet_hd_image(),
        false,
        "host",
        true,
    );
}

#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched emu68-virtionet HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_emu68_virtionet_device_runs_on_our_pcie_library() {
    // DISK form: LIBS:pcie.library loaded from the image.
    run_emu68_virtionet(
        "--pcibridge=pcie-disk",
        &emu68_virtionet_hd_image(),
        false,
        "legacy",
        false,
    );
}

/// Step 5 and step 6 together: Emu68's unmodified driver on an image with
/// **no library files at all**, the library coming from the pcibridge
/// board ROM -- which is what lets a ROM-resident driver be boot-critical.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched emu68-virtionet-rom HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_emu68_virtionet_device_runs_on_the_board_rom_library() {
    run_emu68_virtionet(
        "--pcibridge=pcie",
        &emu68_virtionet_rom_hd_image(),
        true,
        "legacy",
        false,
    );
}

/// A program file whose init is a `bsr.l` into its second hunk, where 1 is returned. So it
/// starts only if `HUNK_RELRELOC32` is applied. It has an advisory hunk as well.
fn far_module() -> Vec<u8> {
    let mut code = vec![0x4A, 0xFC];
    // rt_MatchTag, rt_EndSkip; flags, version, type, priority; name, id, init
    for long in [0u32, 34, 0x0101_0000, 0, 0, 26] {
        code.extend(long.to_be_bytes());
    }
    code.extend([0x61, 0xFF, 0, 0, 0, 0, 0x4E, 0x75, 0, 0]);
    let mut file = Vec::new();
    let mut longs = |v: &[u32]| file.extend(v.iter().flat_map(|l| l.to_be_bytes()));
    longs(&[0x3F3, 0, 2, 0, 1, 9, 1, 0x3E9, 9]);
    longs(&Vec::from_iter(
        code.chunks(4)
            .map(|c| u32::from_be_bytes(c.try_into().unwrap())),
    ));
    longs(&[0x3EC, 5, 0, 2, 6, 14, 18, 22, 0]);
    longs(&[0x3FD, 0x0001_0001, 0x001C_0000]); // one, against hunk 1, at 28; the end
    longs(&[0x2000_1234, 1, 0xFFFF_FFFF, 0x3F2]);
    longs(&[0x3E9, 1, 0x7001_4E75, 0x3F2]); // moveq #1,d0; rts
    file
}

/// `docs/boot-modules.md`: the board ROM starts drivers that the host shows it, before
/// DOS. Two real ones start, with no file of theirs on the disk, and what is damaged is
/// refused and does not keep the others from starting.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM, HDF and Emu68 drivers on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_board_rom_starts_drivers_before_dos() {
    let (rom, hd) = (kickstart_a1200(), hd_image());
    let sata = fixture("M68K_TEST_SATA_DEVICE", "emu68/sata.device");
    let net = fixture("M68K_TEST_VIRTIONET_DEVICE", "emu68/virtionet.device");
    if !have_fixtures(&[&rom, &hd, &sata, &net]) {
        return;
    }
    let dir = std::env::temp_dir().join(format!("machine-hosted-modules-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let whole = std::fs::read(&sata).unwrap();
    std::fs::write(path("cut.device"), &whole[..3000]).unwrap();
    std::fs::write(path("text.device"), "no program").unwrap();
    // Its first relocation is outside the hunk.
    let mut wild = whole.clone();
    let table = wild.windows(4).rposition(|w| w == [0, 0, 3, 0xEC]).unwrap();
    wild[table + 12..table + 16].fill(0x7F);
    std::fs::write(path("wild.device"), wild).unwrap();

    std::fs::write(path("far.device"), far_module()).unwrap();

    // A set of drivers, as scripts/build-driver-rom.sh makes, with the one that counts last of 21.
    let net = std::fs::read(&net).unwrap();
    let names: Vec<String> = (0..20).map(|i| format!("filler{i}.device")).collect();
    let mut set: Vec<(&str, &[u8])> = names.iter().map(|n| (&**n, &b"no program"[..])).collect();
    set.push(("virtionet.device", &net));
    let mut store = vec![0; machine_core::bootmod::size(&set).unwrap()];
    machine_core::bootmod::build(&set, &mut store).unwrap();
    std::fs::write(path("drivers.rom"), store).unwrap();

    let (far, set) = (path("far.device"), path("drivers.rom"));
    let (cut, text, wild, log) = (
        path("cut.device"),
        path("text.device"),
        path("wild.device"),
        path("serial.log"),
    );
    let mut args = vec!["--rom", &rom, "--hostblk", &hd, "--pcibridge=pcie"];
    for module in [&cut, &sata, &text, &wild, &far, &set] {
        args.extend(["--boot-module", module]);
    }
    args.extend(["--max-frames", "900", "--serial-log", &log]);
    let (status, stdout) = run(&args).unwrap();
    eprintln!("exit: {status:?}\n{stdout}");
    let serial = std::fs::read_to_string(&log).unwrap();
    let mut from = 0;
    for marker in [
        "pcie.rom: board ROM loader: library started",
        "boot.modules: cut.device: NOT started: it ends too early",
        "[sata] Units: 00000000", // the virtual bus has no such controller
        "boot.modules: sata.device: started",
        "boot.modules: text.device: NOT started: not a program file",
        "boot.modules: wild.device: NOT started: a relocation is wrong",
        "boot.modules: far.device: started",
        "boot.modules: filler0.device: NOT started: not a program file",
        "boot.modules: filler19.device: NOT started: not a program file",
        "boot.modules: virtionet.device: started",
    ] {
        let at = serial[from..].find(marker);
        from += at.unwrap_or_else(|| panic!("no {marker:?}, or not in order:\n{serial}"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `docs/hostblk-protocol.md` section 4a: Kickstart boots from an ISO as it is, by the file system
/// in `DRIVERS.ROM`, though there is a hard disk, and copies a file of 880 KB from the one to the
/// other. The hard disk is booted if the CD is not marked as bootable, and can then read it, and
/// if there is no file system for it.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM, HDF, AmigaOS 3.2 ISO and DRIVERS.ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_boots_from_an_iso() {
    let (rom, hd) = (kickstart_a1200(), hd_image());
    let iso = fixture("M68K_TEST_ISO", "AmigaOS3.2CD.iso");
    let drivers = fixture("M68K_TEST_DRIVERS_ROM", "DRIVERS.ROM");
    let sata = fixture("M68K_TEST_SATA_DEVICE", "emu68/sata.device");
    if !have_fixtures(&[&rom, &hd, &iso, &drivers, &sata]) {
        return;
    }
    // The startup-sequences are written over in place. The rest of the old one is not reached.
    let put = |image: &mut [u8], old: &[u8], script: &[u8]| {
        let at = image.windows(old.len()).position(|w| w == old);
        let at = at.expect("a startup-sequence");
        assert_eq!(at % 512, 0, "the start of a block");
        image[at..at + script.len()].copy_from_slice(script);
    };
    let mut disk_image = std::fs::read(&hd).unwrap();
    put(
        &mut disk_image,
        b"; $VER: Startup-Sequence_HardDrive",
        b"Echo >DH0:booted disk\nCopy CD0:ADF/Install3.2.adf DH0:copied\nQuit\n",
    );
    let mut iso_image = std::fs::read(&iso).unwrap();
    put(
        &mut iso_image,
        b"; $VER: Startup-Sequence_Preinstallation",
        b"Copy CD0:ADF/Install3.2.adf DH0:copied\nEcho >DH0:booted CD\nQuit\n",
    );

    let dir = std::env::temp_dir().join(format!("machine-hosted-iso-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let (disk, cd) = (path("disk.hdf"), path("cd.iso"));
    let (data_cd, other_cd) = (path("data.iso"), path("other.iso"));
    let log = path("serial.log");
    std::fs::write(&cd, &iso_image).unwrap();
    let mut without = iso_image.clone();
    let system_id = 16 * 2048 + 8;
    assert_eq!(&without[system_id..][..4], b"CDTV");
    without[system_id..][..4].copy_from_slice(b"DATA");
    std::fs::write(&data_cd, &without).unwrap();
    without[system_id..][..10].copy_from_slice(b"AMIGA BOOT");
    std::fs::write(&other_cd, without).unwrap();
    for (cd, modules, booted, copied) in [
        (&cd, &drivers, "CD\n", true),
        (&other_cd, &drivers, "CD\n", true),
        (&data_cd, &drivers, "disk\n", true),
        (&cd, &sata, "disk\n", false),
    ] {
        std::fs::write(&disk, &disk_image).unwrap();
        let (status, stdout) = run(&[
            "--rom",
            &rom,
            "--pcibridge=pcie",
            "--boot-module",
            modules,
            "--iso",
            cd,
            "--hostblk",
            &disk,
            "--hostblk-writable",
            "--max-frames",
            "1500",
            "--serial-log",
            &log,
        ])
        .unwrap();
        // Copied in all cases but the one without a file system.
        let serial = std::fs::read_to_string(&log).unwrap();
        assert_eq!(serial.contains("the CD is NOT mounted"), !copied);
        let context = format!("{cd}, {modules}: {status:?}\n{stdout}");
        assert_eq!(xdftool_read(&disk, "booted"), booted, "{context}");
        if copied {
            let copy = xdftool_read_bytes(&disk, "copied");
            assert_eq!(copy.len(), 901_120);
            let whole = iso_image.chunks(2048).position(|c| copy.starts_with(c));
            let at = whole.expect("a block of the CD") * 2048;
            assert!(copy == iso_image[at..at + copy.len()], "the copy differs");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `docs/virtio-disk.md`: Kickstart boots from a `--virtio-disk` with AmigaPorts' driver from
/// the board ROM, and no other disk, and a file that the startup-sequence writes is in the
/// image. By INTx, and by MSI-X on a bus that is like a real host's. Then read-only, where the
/// image has to stay as it was.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM, HDF and AmigaPorts' virtioblk.device on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_boots_from_a_virtio_disk() {
    let (rom, hd) = (kickstart_a1200(), hd_image());
    let driver = fixture("M68K_TEST_VIRTIOBLK_DEVICE", "emu68/virtioblk.device");
    if !have_fixtures(&[&rom, &hd, &driver]) {
        return;
    }
    // FFS has no checksum over a file's data, so a script no longer than the file's first block
    // can be put over the startup-sequence. What it writes is not in the script as such.
    let mut image = std::fs::read(&hd).unwrap();
    let find = |image: &[u8], what: &[u8]| image.windows(what.len()).position(|w| w == what);
    let script = b"Echo >SYS:virtio.txt \"written by\" \"the Amiga\"\nQuit\n";
    let written = b"written by the Amiga\n";
    let at = find(&image, b"; $VER: Startup-Sequence_HardDrive").expect("a startup-sequence");
    assert_eq!(at % 512, 0, "the start of a data block");
    image[at..at + script.len()].copy_from_slice(script);
    assert!(find(&image, written).is_none());

    let dir = std::env::temp_dir().join(format!("machine-hosted-virtio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let (disk, log) = (path("disk.hdf"), path("serial.log"));
    let host: &[&str] = &["--pcibridge-msix", "--pcibridge-layout=host"];
    for (writable, extra, interrupt) in [
        (true, &[][..], "INTx"),
        (true, host, "MSI-X"),
        (false, &[], "INTx"),
    ] {
        std::fs::write(&disk, &image).unwrap();
        let mut args = vec!["--rom", &rom, "--pcibridge=pcie", "--boot-module", &driver];
        args.extend([
            "--virtio-disk",
            &disk,
            "--max-frames",
            "900",
            "--serial-log",
            &log,
        ]);
        args.extend(extra);
        if writable {
            args.push("--virtio-disk-writable");
        }
        let (status, stdout) = run(&args).unwrap();
        let serial = std::fs::read_to_string(&log).unwrap();
        let context = format!("writable {writable}, {interrupt}: {status:?}\n{stdout}\n{serial}");
        assert!(serial.contains("[virtioblk] Boot node DH0"), "{context}");
        assert!(serial.contains(interrupt), "{context}");
        let after = std::fs::read(&disk).unwrap();
        if writable {
            assert!(find(&after, written).is_some(), "{context}");
        } else {
            assert!(after == image, "a read-only disk was written to: {context}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// M2 (`docs/pcie-library.md` §14): the same probe against a bus that behaves
/// like a real host -- every BAR already assigned by "firmware" inside a PCI
/// window the host publishes, and RAM visible to devices at a bus address
/// that is NOT the guest's. The library must keep the firmware BARs, take its
/// window from the host, and translate every RAM address through the host's
/// DMA table; the probe checks each answer against the card's raw registers.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pcieprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pcieprobe_proves_the_pcie_library_on_a_host_layout() {
    run_pcieprobe(
        "--pcibridge=pcie-disk",
        &pcieprobe_hd_image(),
        false,
        "host",
        false,
    );
}

/// The host layout, with the library coming from the board ROM.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pcierom HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pcie_board_rom_library_follows_a_host_layout() {
    run_pcieprobe("--pcibridge=pcie", &pcierom_hd_image(), true, "host", false);
}

/// The real-binary version of the above: Emu68's unmodified driver DMAs
/// through the library's translation to bus addresses that differ from the
/// guest's, against firmware-assigned BARs. The negative control (the same
/// library ignoring the DMA map) fails this test with `io_Error 10`.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched emu68-virtionet HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_emu68_virtionet_device_runs_on_a_host_layout() {
    run_emu68_virtionet(
        "--pcibridge=pcie-disk",
        &emu68_virtionet_hd_image(),
        false,
        "host",
        false,
    );
}

/// Board ROM library and a host layout and Emu68's driver, together.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched emu68-virtionet-rom HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_emu68_virtionet_device_on_the_board_rom_follows_a_host_layout() {
    run_emu68_virtionet(
        "--pcibridge=pcie",
        &emu68_virtionet_rom_hd_image(),
        true,
        "host",
        false,
    );
}

/// A SANA-II conformance gate for `virtionet.device`, using `SanaConform`
/// -- a prebuilt m68k Shell tool from `~/src/sana2loop` (the project
/// owner's own hardware-free SANA-II `loopback.device` project, BSD
/// 2-Clause -- freely copyable/redistributable here, provenance recorded
/// in `scripts/patch-sanaconform-hdf.sh` and `docs/virtionet.md` §7/§8).
/// This is an ADDITIVE gate on top of the first-packet test above: it
/// pins today's honest SANA-II surface -- including the driver's
/// recorded scope-downs (`docs/virtionet.md` §7) -- as POSITIVE evidence
/// read back from the probe's own redirected log, not absence of
/// complaint.
///
/// Read `sanaconform.c` (`~/src/sana2loop/src/tools/sanaconform.c`)
/// before touching this test: every probe step it runs against a real
/// device is bounded --
///
/// - every command other than the self-echo round trip's `CMD_WRITE`/
///   `CMD_READ` is a plain synchronous `DoIO()` against a command
///   `virtionet_device.c`'s own `VNetBeginIO` completes immediately
///   (`TermIO()` inline, confirmed by reading that switch statement:
///   every case other than `CMD_READ`/`CMD_WRITE` sets `io_Error` and
///   falls through to `TermIO(io)`);
/// - the self-echo round trip's own wait is an explicit bounded poll
///   (`CheckIO()` in a 50-iteration `Delay(1)` loop, ~1 second ceiling,
///   then `AbortIO()` -- never a raw blocking `WaitIO()`) --
///
/// and, specific to THIS driver: `sanaconform.c`'s self-echo step opens
/// its second (write-partner) handle with a HARDCODED `"loopback.device"`
/// string, not the `DEVICE` argument SanaConform was actually invoked
/// with (confirmed by reading the source -- an upstream quirk of the
/// tool, not this project's doing). Since this image carries no
/// `loopback.device` at all, that second `OpenDevice()` always fails and
/// the tool takes its own graceful "couldn't open a second handle" path
/// -- bounded either way, and, separately, `virtionet.device` is itself
/// single-opener (`docs/virtionet.md` §7: a second `Open` of unit 0 is
/// refused with `IOERR_UNITBUSY`), so the self-echo round trip was never
/// going to complete against this driver regardless of that upstream
/// quirk. Both are asserted below as the expected, graceful skip.
///
/// `scripts/patch-sanaconform-hdf.sh`'s image has no `VNetTest` (see that
/// script's own comment): `SanaConform`'s `CONFIG ONLINE` invocation is
/// the only opener, and its own probe -- not `VNetTest` -- exercises the
/// driver's full `DevInit` chain via `OpenDevice`.
///
/// The image is COPIED to a temp path before boot (never the checked-in
/// fixture): the guest writes `SYS:sanaconform.log`, and mutating the
/// fixture in place would make repeat runs stop being idempotent.
///
/// `--max-frames`: sized up from the first-packet test's own 3000 (which
/// covers one `VNetTest` open/tx/rx). `SanaConform`'s own probe issues
/// several more synchronous commands before its one bounded ~1s poll, so
/// this test uses 4000 for margin; the original `Startup-Sequence`'s own
/// later commands (`EndCLI` included) still run well inside that budget,
/// which is itself positive evidence the redirected log was closed and
/// flushed to disk before cutoff.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched sanaconform HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_sanaconform_gates_virtionet_device() {
    let rom = kickstart_a1200();
    let hd_fixture = sanaconform_hd_image();
    if !have_fixtures(&[&rom, &hd_fixture]) {
        return;
    }

    // Never boot the checked-in fixture directly -- the guest writes
    // SYS:sanaconform.log onto it, so every run must start from a fresh
    // copy.
    let hd = std::env::temp_dir().join(format!(
        "machine-hosted-sanaconform-{}.hdf",
        std::process::id()
    ));
    std::fs::copy(&hd_fixture, &hd).unwrap_or_else(|e| panic!("copy {hd_fixture} -> {hd:?}: {e}"));
    let hd = hd.to_str().unwrap().to_string();

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-sanaconform-{}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--hostblk-writable",
        "--pcibridge",
        "--max-frames",
        "4000",
        "--max-instructions",
        "2500000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let log = xdftool_read(&hd, "sanaconform.log");
    eprintln!("SYS:sanaconform.log:\n{log}");

    // Positive evidence, in the exact order sanaconform.c emits it
    // (read directly from ~/src/sana2loop/src/tools/sanaconform.c).
    for marker in [
        // Header: which device/unit was probed, and that OpenDevice
        // itself succeeded (DevInit ran here -- this is the only opener
        // on this image).
        "SanaConform: probing virtionet.device unit 0",
        "OpenDevice: OK (Rev 2/3/7 buffer/DMA hooks all accepted without error --",
        // CONFIG (opt-in): a fresh Open always resets `configured` to
        // false (virtionet_device.c's own DevInit-time reseed), so the
        // first S2_CONFIGINTERFACE on this unit always succeeds.
        "CONFIG: configured with the driver's own factory address",
        // ONLINE (opt-in): now configured, S2_ONLINE succeeds.
        "S2_ONLINE: OK",
        // S2_DEVICEQUERY: the driver's actual reported values --
        // computed from virtionet_device.h's VNET_FRAME_MAX (1514) minus
        // VNET_ETH_HDR_LEN (14) = 1500, BPS is this driver's placeholder link-speed constant
        // (1000000000, virtio-net models no real link speed), and
        // HardwareType 1 is S2WireType_Ethernet.
        "S2_DEVICEQUERY: MTU=1500 BPS=1000000000 HardwareType=1",
        // Rev 4 RawMTU: this driver's own struct Sana2DeviceQuery (no
        // RawMTU field at all) is smaller than SanaConform's own
        // extended query struct, so SizeSupplied comes back clamped to
        // the driver's native (pre-Rev-4) size -- an expected, honest
        // scope-down, not a probe failure.
        "  Rev 4 RawMTU: not supported (SizeSupplied=30 bytes, pre-Rev-4 driver)",
        // Station address: current == factory at a fresh open (both
        // reseeded from the same VNET_HW_MAC at every 0->1 Open).
        "Station address: 02:6d:36:4b:00:01",
        // Rev 4 additions this driver doesn't recognise at all (not in
        // its BeginIO switch -- confirmed by reading virtionet_device.c:
        // both fall through to `default: io_Error = IOERR_NOCMD`).
        "S2_GETPEERADDRESS: not implemented (pre-Rev-4 driver)",
        "S2_GETDNSADDRESS: not implemented (pre-Rev-4 driver)",
        // Self-echo round trip: expected, graceful skip (see this test's
        // own doc comment for the two independent reasons this always
        // takes this path against this driver/tool combination).
        "Self-echo round trip: skipped (couldn't open a second handle on unit 0)",
    ] {
        assert!(
            log.contains(marker),
            "expected SYS:sanaconform.log to contain {marker:?} -- \
             log:\n{log}"
        );
    }

    // No assertion may pass on absence alone (task discipline): the
    // markers above are POSITIVE lines sanaconform.c prints for exactly
    // this driver's exact behavior, not the mere absence of a `FAIL` or
    // `PASS` verdict -- SanaConform itself has no single overall verdict
    // line (unlike VNetTest/PCIProbe's own "result: ALL PASS"), so there
    // is nothing to additionally assert the negative of here.

    let _ = std::fs::remove_file(&serial_log_path);
    let _ = std::fs::remove_file(&hd);
}

/// The roadmap's Phase 3 exit criterion made into a single boot: ONE
/// unattended run of the composed `unattended_hd_image()` fixture, proving
/// Workbench on the rtgboard RTG screen AND scripted pointer/click input
/// AND a virtio-net first-packet round trip AND a positive storage write/
/// readback -- all in the same boot, not four separate ones. This test
/// composes three sibling proofs already pinned elsewhere in this file
/// rather than inventing new markers or floors:
/// - `kickstart_3_2_2_a1200_workbench_renders_through_the_rtgboard_card_driver`
///   and `scripted_pointer_and_double_click_work_on_the_rtgboard_rtg_screen`
///   for the RTG desktop, pointer and click evidence;
/// - `kickstart_3_2_2_a1200_virtionet_first_packet_round_trip` for the
///   virtio-net DevInit/tx/rx chain and its host-side frame capture.
///
/// Every floor below is either the cited sibling's own pinned number, or
/// re-measured directly on THIS composed fixture by the supervisor's own
/// probe runs on this machine, 2026-09-15:
/// - the input timeline is copied verbatim from the pointer/click sibling
///   (same `SLEEP`/`MOVE`/double-click script and frame numbers) -- the
///   probe confirmed the composed boot's desktop is already up by frame
///   4600, with the same 31,9xx non-background-pixel / 6-colour stats as
///   the rtgboard-only sibling, so that sibling's timeline transfers here
///   unchanged;
/// - all ten virtio-net serial markers and the host-side frame capture
///   from `kickstart_3_2_2_a1200_virtionet_first_packet_round_trip` were
///   confirmed present, verbatim, in the composed boot's serial log;
/// - click evidence was re-measured on this exact composed image rather
///   than assumed from the sibling: closed desktop (captures 1-2) measured
///   9,093 white / 6,599 black pixels, the open SYS drawer (capture 3)
///   measured 13,110 white / 11,298 black -- close to, but not identical
///   to, the pointer/click sibling's own 13,181/11,221 and 13,121/11,281
///   run-to-run readings, so the same floors (white >= 11,000, black
///   >= 9,500) apply here with the same margin logic.
///
/// The one deliberate addition over all three siblings: after the run,
/// `SYS:unattended-boot.txt` is read back with `xdftool_read` and must
/// contain `UNATTENDED-BOOT-STORAGE-OK`. Booting successfully from
/// `--hostblk` is only ever *implicit* storage evidence -- the guest could
/// still be silently failing to actually write back to the medium, and
/// silent failure is this platform's norm (see this file's other tests'
/// own doc comments for examples). This is the first test in this file to
/// demand a positive, guest-written readback as its storage proof.
///
/// Like `kickstart_3_2_2_a1200_sanaconform_gates_virtionet_device` above,
/// the fixture is copied to a temp path and booted `--hostblk-writable`:
/// the guest writes `unattended-boot.txt` onto it, and mutating the
/// checked-in fixture in place would break idempotency across runs.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched unattended HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_boots_unattended_to_rtg_workbench_with_input_storage_network() {
    let rom = kickstart_a1200();
    let hd_fixture = unattended_hd_image();
    if !have_fixtures(&[&rom, &hd_fixture]) {
        return;
    }

    // Never boot the checked-in fixture directly -- the guest writes
    // SYS:unattended-boot.txt onto it, so every run must start from a
    // fresh copy (same pattern as the sanaconform test above).
    let hd = std::env::temp_dir().join(format!(
        "machine-hosted-unattended-{}.hdf",
        std::process::id()
    ));
    std::fs::copy(&hd_fixture, &hd).unwrap_or_else(|e| panic!("copy {hd_fixture} -> {hd:?}: {e}"));
    let hd = hd.to_str().unwrap().to_string();

    let script_path = std::env::temp_dir().join(format!(
        "machine-hosted-unattended-{}.input",
        std::process::id()
    ));
    std::fs::write(
        &script_path,
        "SLEEP 5100\n\
         MOVE 100 100\nSLEEP 150\n\
         MOVE 500 380\nSLEEP 200\n\
         MOVE 42 73\nSLEEP 10\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n",
    )
    .expect("write input script");

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-unattended-{}.serial.log",
        std::process::id()
    ));

    let base_path = screenshot_path("unattended");
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--hostblk-writable",
        "--pcibridge",
        "--rtgboard",
        "640x480",
        "--rtgboard-format",
        "rgb565",
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        base_path.to_str().unwrap(),
        "--screenshot-frame",
        "5200",
        "--screenshot-every",
        "220",
        "--max-frames",
        "5700",
        "--max-instructions",
        "5000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    // Assertion (a): the final --screenshot-every capture actually fired
    // (kickstart_3_2_2_a1200_workbench... / scripted_pointer... sibling
    // pattern).
    assert!(
        stdout.contains("screenshot: frame 5640"),
        "expected the final --screenshot-every capture to actually fire by frame 5640"
    );

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    // Assertion (b): rtgboard driver-narration markers, verbatim from
    // scripted_pointer_and_double_click_work_on_the_rtgboard_rtg_screen.
    for marker in [
        "rtgboard: FindCard: board at",
        "rtgboard: InitCard: rtg.library version",
        "rtgboard: SetGC 640x480 committed: APPLIED",
        "rtgboard: SetPanning: offset 0x0 committed: APPLIED",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the driver's serial narration to contain {marker:?}; \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("committed: REJECTED"),
        "expected no rejected mode/panning commit; serial log:\n{serial_log}"
    );

    // Assertion (c): virtio-net serial markers, verbatim from
    // kickstart_3_2_2_a1200_virtionet_first_packet_round_trip.
    for marker in [
        "VNETDEV: DevInit entry",
        "VNETDEV: DevInit: capabilities common ",
        "VNETDEV: DevInit: features negotiated (VERSION_1, NET_F_MAC)",
        "VNETDEV: DevInit: MAC 02:6D:36:4B:00:01",
        "VNETDEV: DevInit complete, DRIVER_OK set",
        "VNETTEST opendevice: PASS",
        "VNETTEST tx frame: dst FF:FF:FF:FF:FF:FF ethertype $88B5 payload \"M68KVNET-TX-0001\" (16 bytes)",
        "VNETDEV: isr: first queue interrupt observed (device INTx via INT2)",
        "VNETTEST cmd_read: PASS received frame ethertype $88B5 payload \"M68KVNET-RX-REPLY-0001\" (22 bytes)",
        "VNETTEST result: ALL PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains(" FAIL"),
        "expected no failing check anywhere in the serial log:\n{serial_log}"
    );

    // Assertion (d): host-side network evidence, verbatim from
    // kickstart_3_2_2_a1200_virtionet_first_packet_round_trip.
    let expected_frame_hex = "ff ff ff ff ff ff 02 6d 36 4b 00 01 88 b5 4d 36 \
        38 4b 56 4e 45 54 2d 54 58 2d 30 30 30 31 00 00 00 00 00 00 00 00 00 \
        00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00";
    assert!(
        stdout.contains("pcibridge net harness: 1 frame(s) transmitted by the guest"),
        "expected --inspect to report exactly one transmitted frame:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("frame 0: 60 byte(s): {expected_frame_hex}")),
        "expected the recorded frame's exact bytes:\n{stdout}"
    );

    // Assertion (e): pointer/click input evidence, verbatim from
    // scripted_pointer_and_double_click_work_on_the_rtgboard_rtg_screen.
    assert!(
        stdout.contains("MouseX 42  MouseY 73"),
        "expected IntuitionBase->MouseX/MouseY to read back exactly (42, 73) \
         on this RTG screen, un-doubled: {stdout}"
    );
    assert!(
        stdout.contains("EVENT_COUNT 0  EVENT_OVERFLOW 0"),
        "expected the input card's queue fully drained with no drops by the end of the run: {stdout}"
    );

    // Assertion (f): all three captures decode to exactly 640x480.
    let capture1 = base_path.with_file_name(format!(
        "{}-005200.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture2 = base_path.with_file_name(format!(
        "{}-005420.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture3 = base_path.with_file_name(format!(
        "{}-005640.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));

    let (width1, height1, rgba1) = decode_png(&capture1);
    let (width2, height2, rgba2) = decode_png(&capture2);
    let (width3, height3, rgba3) = decode_png(&capture3);
    for (width, height) in [(width1, height1), (width2, height2), (width3, height3)] {
        assert_eq!(
            (width, height),
            (640, 480),
            "an RTG screenshot's dimensions come from the driver-programmed mode"
        );
    }

    // Assertion (g): pointer evidence on all three captures -- see
    // `red_pointer_pixels` and this test's doc comment.
    red_pointer_pixels(width1, &rgba1, 100, 100);
    red_pointer_pixels(width2, &rgba2, 500, 380);
    red_pointer_pixels(width3, &rgba3, 42, 73);

    // Assertion (h): click evidence, same floors as the pointer/click
    // sibling, re-measured on this composed fixture (see this test's doc
    // comment for the measured numbers and comparison against the
    // sibling's own readings).
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let white3 = rgba3.chunks(4).filter(|px| *px == WHITE).count();
    let black3 = rgba3.chunks(4).filter(|px| *px == BLACK).count();
    assert!(
        white3 >= 11_000,
        "expected the SYS drawer's white furniture on capture 3, got {white3} \
         white pixels -- 9,093 would mean the closed desktop (click opened \
         nothing); see this test's doc comment"
    );
    assert!(
        black3 >= 9_500,
        "expected the SYS drawer's black furniture/text on capture 3, got \
         {black3} black pixels -- 6,599 would mean the closed desktop (click \
         opened nothing); see this test's doc comment"
    );

    let white1 = rgba1.chunks(4).filter(|px| *px == WHITE).count();
    assert!(
        white1 < 11_000,
        "expected capture 1's closed-desktop white count (measured 9,093) to \
         sit below the open-drawer floor used above, as a control showing \
         that floor genuinely discriminates within this same run -- got \
         {white1}"
    );

    // Assertion (i): storage -- the one deliberate addition over the three
    // siblings above (see this test's doc comment).
    let log = xdftool_read(&hd, "unattended-boot.txt");
    assert!(
        log.contains("UNATTENDED-BOOT-STORAGE-OK"),
        "expected SYS:unattended-boot.txt to contain UNATTENDED-BOOT-STORAGE-OK -- log:\n{log}"
    );

    // Assertion (j): cleanup, matching the siblings (screenshots are left
    // behind, same as every other test in this file).
    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&serial_log_path);
    let _ = std::fs::remove_file(&hd);
}

#[test]
#[ignore = "requires the AROS ROM pair on disk; run with --ignored"]
fn aros_68k_pair() {
    if !Path::new(AROS_MAIN).exists() || !Path::new(AROS_EXT).exists() {
        eprintln!("SKIP: AROS ROM pair not present");
        return;
    }
    let (status, stdout) = run(&[
        "--cpu-speed",
        "cycle",
        "--rom",
        AROS_MAIN,
        "--ext-rom",
        AROS_EXT,
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("PHASE1 HOSTED:"),
        "expected a final status line regardless of how far boot got"
    );
}

/// `--cpu-speed max`'s required evidence (ADR 0006, "Evidence required
/// before max mode is called working"; plan step 7.4): a max-mode boot to
/// Workbench with scripted input and serial markers, and timer.device
/// keeping real time. Combined into one test rather than two, since both
/// need the same ~150 real-second scripted boot-and-navigate sequence
/// under max mode's wall-clock pacing (deliberately much slower in real
/// time than the equivalent cycle-mode test, since pacing device time to
/// the wall clock is the entire point) and running it twice would only
/// double that cost for no additional coverage.
///
/// Reuses `scripted_typing_in_a_shell_opened_three_double_clicks_deep_is_echoed`'s
/// three-double-clicks-deep Shell, then types four separate commands
/// (`WAIT 8`, `ECHO MARK1 >SER:`, `WAIT 5`, `ECHO MARK2 >SER:`), each submitted with
/// its own `Return` -- AmigaDOS's Shell does not treat `;` as a
/// multi-command separator the way a Unix shell does (a first attempt at
/// one `;`-joined line just ran `ECHO` with everything after its
/// redirection folded into its own argument text, so `WAIT`/the second
/// `ECHO` never ran at all: `MARK2` never appeared on serial). `WAIT 8` is
/// there so that the rest is typed ahead while it runs. Otherwise a CPU fast
/// enough to print `MARK1` before `WAIT 5` has been typed adds that typing to
/// the gap (0.7 s on `m68k-vp`). The child's stdout is read
/// incrementally (not captured to a string and inspected afterward, like
/// every other test in this file) so each `GUEST | MARK*` line can be
/// timestamped the moment it is read -- that gap is the evidence, not
/// anything the guest itself reports.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn max_cpu_speed_boots_to_workbench_and_keeps_real_time_across_wait_5() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let script_path = std::env::temp_dir().join(format!(
        "machine-hosted-max-timer-{}.input",
        std::process::id()
    ));
    std::fs::write(
        &script_path,
        "SLEEP 4200\n\
         MOVE 42 73\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n\
         MOVE 170 84\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n\
         MOVE 192 108\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 600\n\
         TYPE \"WAIT 8\"\nSLEEP 15\nKEYDOWN 0x44\nSLEEP 2\nKEYUP 0x44\nSLEEP 15\n\
         TYPE \"ECHO MARK1 >SER:\"\nSLEEP 15\nKEYDOWN 0x44\nSLEEP 2\nKEYUP 0x44\nSLEEP 15\n\
         TYPE \"WAIT 5\"\nSLEEP 15\nKEYDOWN 0x44\nSLEEP 2\nKEYUP 0x44\nSLEEP 15\n\
         TYPE \"ECHO MARK2 >SER:\"\nSLEEP 15\nKEYDOWN 0x44\nSLEEP 2\nKEYUP 0x44\nSLEEP 600\n",
    )
    .expect("write input script");

    let mut child = Command::new(env!("CARGO_BIN_EXE_machine-hosted"))
        .args([
            "--rom",
            &rom,
            "--hostblk",
            &hd,
            "--input-script",
            script_path.to_str().unwrap(),
            "--cpu-speed",
            "max",
            "--max-frames",
            "8300",
            "--max-instructions",
            "0",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn machine-hosted");

    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut mark1_at: Option<std::time::Instant> = None;
    let mut mark2_at: Option<std::time::Instant> = None;
    let mut saw_final_status = false;
    let mut all_lines = Vec::new();

    loop {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).expect("read child stdout");
        if n == 0 {
            break; // EOF -- child exited
        }
        let now = std::time::Instant::now();
        let trimmed = line.trim_end().to_string();
        if trimmed.contains("MARK1") && mark1_at.is_none() {
            mark1_at = Some(now);
        }
        if trimmed.contains("MARK2") && mark2_at.is_none() {
            mark2_at = Some(now);
        }
        if trimmed.starts_with("host  | PHASE1 HOSTED:") {
            saw_final_status = true;
        }
        all_lines.push(trimmed);
    }
    let status = child.wait().expect("wait for machine-hosted");
    let stdout_text = all_lines.join("\n");
    eprintln!("exit: {status:?}");
    eprintln!("{stdout_text}");

    assert!(
        saw_final_status,
        "expected a final PHASE1 HOSTED status line -- output:\n{stdout_text}"
    );

    let mark1_at =
        mark1_at.unwrap_or_else(|| panic!("never saw MARK1 on serial -- output:\n{stdout_text}"));
    let mark2_at =
        mark2_at.unwrap_or_else(|| panic!("never saw MARK2 on serial -- output:\n{stdout_text}"));

    let gap = mark2_at.duration_since(mark1_at).as_secs_f64();
    eprintln!("measured Wait 5 gap under --cpu-speed max: {gap:.3}s");
    assert!(
        (gap - 5.0).abs() <= 0.5,
        "expected the Wait 5 gap to be 5s +/- 0.5s under --cpu-speed max (timer.device keeping \
         real time, ADR 0006), measured {gap:.3}s -- output:\n{stdout_text}"
    );

    // Regression check for the `slept` sleep-accounting bug (fixed
    // 2026-09-28, `run.rs`'s STOP-path sleep loop): before the fix,
    // `slept` accumulated the *nominal* sleep slice requested rather than
    // the measured elapsed time, so `std::thread::sleep`'s routine
    // overshoot was silently reclassified as busy. This run starts with
    // an unscripted `SLEEP 4200` (84 guest seconds) during which the
    // guest spends long stretches parked in STOP -- exactly the idle-heavy
    // shape that bug corrupted worst -- so its self-reported busy share of
    // wall should stay a small minority. The true figure measured
    // independently against a 1 kHz `samply` CPU-busy profile of a
    // comparable boot workload is 3.8-4.0% of wall
    // (`docs/cpu-core-c0-profile.md`); the pre-fix bug reported 38.2% on
    // that same workload. This bound (50%) is deliberately loose --
    // roughly an order of magnitude of headroom over the true figure --
    // so it catches a regression back toward that bug's magnitude without
    // being sensitive to a loaded CI box's ordinary timing noise.
    let timing_line = all_lines
        .iter()
        .rev()
        .find(|l| l.contains("max-mode timing:"))
        .unwrap_or_else(|| panic!("never saw a 'max-mode timing:' line -- output:\n{stdout_text}"));
    let field = |name: &str| -> f64 {
        let marker = format!("{name}=");
        let start = timing_line
            .find(&marker)
            .unwrap_or_else(|| panic!("no '{marker}' in timing line: {timing_line}"))
            + marker.len();
        let rest = &timing_line[start..];
        let end = rest.find(['s', ' ']).unwrap_or(rest.len());
        rest[..end]
            .parse::<f64>()
            .unwrap_or_else(|e| panic!("bad {name} field in '{timing_line}': {e}"))
    };
    let wall = field("wall");
    let busy = field("busy");
    let busy_share = busy / wall;
    eprintln!(
        "self-reported max-mode timing: wall={wall:.3}s busy={busy:.3}s ({:.1}% of wall)",
        busy_share * 100.0
    );
    assert!(
        busy_share < 0.5,
        "expected busy time to be a small minority of wall time on this idle-heavy scripted \
         boot (true figure is single-digit percent, per docs/cpu-core-c0-profile.md) -- got \
         {:.1}% of wall, which looks like a regression of the `slept` sleep-accounting bug \
         fixed 2026-09-28 -- timing line: {timing_line}",
        busy_share * 100.0
    );

    let _ = std::fs::remove_file(&script_path);
}

/// The CPU benchmark's real-ROM proof (docs/bus-fast-path-plan.md step 8):
/// boots the `m68k-machine-cpubench.hdf` fixture under `--cpu-speed max`
/// (cycle mode budgets the guest CPU to 14.19 MHz -- ADR 0006 -- which
/// would make every rate this program reports meaningless, not just slow)
/// and reads `CPUBench`'s own `CPUBENCH ...` lines back off `SER:` (the
/// same `--serial-log` mechanism `kickstart_3_2_2_a1200_pciprobe_proves_
/// the_prometheus_library_api` above uses, simpler than the scripted-Shell
/// approach the `Wait 5` timer test needs: `CPUBench` runs automatically
/// from `S/Startup-Sequence`, before Workbench even loads, so there is no
/// Shell to open or mouse to script here at all).
///
/// Deliberately asserts only that every kernel *reported*, with a
/// positive rate, plus the final `CPUBENCH DONE` marker -- never a speed
/// threshold (the task this test was written for is explicit about this:
/// a threshold baked into a test is either a false failure the first time
/// this machine gets faster, or a stale check nobody adjusts back down
/// when it gets slower). The actual numbers belong in
/// `docs/bus-fast-path-plan.md`'s own step 8 table, gathered by hand
/// alongside the bare `cpu-bench` harness's numbers on the same kernels.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched cpubench HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_cpubench_reports_every_kernel_under_max_speed() {
    let rom = kickstart_a1200();
    let hd = cpubench_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-cpubench-{}.serial.log",
        std::process::id()
    ));

    // Generous budgets: CPUBench's eleven kernels each calibrate to ~1
    // real second, CoreMark's own auto-iteration calibration typically
    // runs ~10 real seconds on top of that, and max mode advances guest
    // frames at roughly one per 20ms of real time regardless of how busy
    // the CPU is (docs/adr-0006's own measurements) -- so 6000 frames is
    // about 120 real seconds of headroom over the ~35-50s this run is
    // expected to actually need. No instruction limit: 5 billion used to
    // be generous, and `m68k-vp` can do them in 20 seconds.
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "max",
        "--max-frames",
        "6000",
        "--max-instructions",
        "0",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    // Order matches kernels.s's own _KernelTable exactly (that file's
    // header comment is the authoritative list).
    const KERNEL_NAMES: [&str; 11] = [
        "reg_addq_bra",
        "reg_tst_bne",
        "reg_mix",
        "mem_copy",
        "mem_fill",
        "struct_walk",
        "movem_saverestore",
        "jsr_rts_chain",
        "muldiv_mix",
        "bitfield_ops",
        "cmp_branchy",
    ];

    println!("CPUBench (max mode, in-machine) results:");
    println!(
        "{:<20} {:>14} {:>14} {:>12}",
        "kernel", "instructions", "microseconds", "M instr/s"
    );

    for name in KERNEL_NAMES {
        let prefix = format!("CPUBENCH {name} ");
        // `--serial-log` captures the same "GUEST | ..."/"host  | ..."
        // console lines `run()`'s own stdout does (confirmed by reading
        // the file directly), not bare serial bytes -- so the marker is
        // found with `contains`/`find` (a substring), never
        // `starts_with` on the whole line, and everything from the
        // marker onward (not the whole line, which still has "GUEST | "
        // ahead of it) is what gets split into fields.
        let full_line = serial_log
            .lines()
            .find(|l| l.contains(&prefix))
            .unwrap_or_else(|| {
                panic!("never saw a \"{prefix}...\" line on serial -- serial log:\n{serial_log}")
            });
        let line = &full_line[full_line.find(&prefix).unwrap()..];
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(
            fields.len(),
            5,
            "expected \"CPUBENCH {name} <instructions> <microseconds> <mips>\", got {line:?}"
        );
        let instructions: u64 = fields[2]
            .parse()
            .unwrap_or_else(|e| panic!("parse instructions in {line:?}: {e}"));
        let microseconds: u64 = fields[3]
            .parse()
            .unwrap_or_else(|e| panic!("parse microseconds in {line:?}: {e}"));
        let mips: f64 = fields[4]
            .parse()
            .unwrap_or_else(|e| panic!("parse M instr/s in {line:?}: {e}"));
        assert!(
            instructions > 0,
            "expected a positive instruction count for kernel {name}, got {line:?}"
        );
        assert!(
            microseconds > 0,
            "expected a positive elapsed time for kernel {name}, got {line:?}"
        );
        assert!(
            mips > 0.0,
            "expected a positive M instr/s rate for kernel {name}, got {line:?}"
        );
        println!("{name:<20} {instructions:>14} {microseconds:>14} {mips:>12.1}");
    }

    // CoreMark: a positive iterations/sec rate is required; the "CoreMark
    // 1.0 : ..." validated score line is printed only if the run's CRCs
    // matched the standard performance-run seeds (core_portme.c's own
    // comment on this) -- present in every run this project has observed,
    // but not asserted here, in keeping with this test's "report, don't
    // threshold" posture.
    let coremark_prefix = "CPUBENCH coremark ";
    let coremark_full_line = serial_log
        .lines()
        .find(|l| l.contains(coremark_prefix))
        .unwrap_or_else(|| {
            panic!(
                "never saw a \"{coremark_prefix}...\" line on serial -- serial log:\n{serial_log}"
            )
        });
    let coremark_line = &coremark_full_line[coremark_full_line.find(coremark_prefix).unwrap()..];
    let coremark_rate: f64 = coremark_line
        .split_whitespace()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("parse CoreMark iterations/sec in {coremark_line:?}"));
    assert!(
        coremark_rate > 0.0,
        "expected a positive CoreMark iterations/sec rate, got {coremark_line:?}"
    );
    println!("coremark             iterations/sec = {coremark_rate:.3}");

    if let Some(score_line) = serial_log.lines().find(|l| l.contains("CoreMark 1.0")) {
        println!("{score_line}");
    } else {
        println!("(no validated \"CoreMark 1.0 : ...\" score line printed -- see serial log)");
    }

    assert!(
        serial_log.lines().any(|l| l.contains("CPUBENCH DONE")),
        "never saw the final \"CPUBENCH DONE\" marker -- serial log:\n{serial_log}"
    );
}

/// `--cpu-speed fixed` (`docs/cpu-core-proposal.md` §5.2, `docs/
/// deterministic-mode.md`): the re-baselined gates for milestone C1's
/// second slice. This section is deliberately a small, additive set of
/// `fixed`-mode siblings to a handful of the *early-boot, frame-indexed*
/// gates above -- not a wholesale port of every `--max-frames` test in
/// this file. `docs/deterministic-mode.md`'s own "which gates were
/// re-baselined" section explains why: early-boot markers, `--inspect`
/// snapshots, and `--serial-script`/`--trigger-illegal-after-frames`
/// timing are all indexed by chipset *frame* number, which `fixed` mode
/// advances identically to `cycle` mode (both call `service_host_serial`
/// once per changed frame) -- so these pass at the *same* `--max-frames`
/// values, unchanged. Deep Workbench-desktop and disk-I/O-bound gates
/// depend on real per-instruction cycle cost (disk completion polling
/// loops, hardware-calibrated delay loops), which `fixed` mode does not
/// preserve -- `docs/deterministic-mode.md` documents that divergence
/// with measurements rather than attempting to force those gates through
/// on a guessed larger frame budget.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("PHASE1 HOSTED:"),
        "expected a final status line regardless of how far boot got"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_introspection_finds_a_healthy_exec_base`,
/// same `--max-frames 200` -- see this section's own doc comment for why
/// no re-baselining was needed for this one.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_introspection_finds_a_healthy_exec_base_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("introspect: ExecBase at"),
        "expected a well-formed ExecBase to be found on a real Kickstart boot"
    );
    assert!(
        !stdout.contains("no plausible ExecBase"),
        "exec should have finished initialising by frame 200"
    );
    assert!(
        stdout.contains("resident modules initialised:"),
        "expected the resident-module count line"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_configures_the_pcibridge_board`,
/// same `--max-frames 200` -- see this section's own doc comment.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_configures_the_pcibridge_board_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
        "--inspect",
        "--pcibridge",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("introspect: ExecBase at"),
        "expected a well-formed ExecBase to be found on a real Kickstart boot"
    );
    assert!(
        !stdout.contains("no plausible ExecBase"),
        "exec should have finished initialising by frame 200"
    );
    let placed_line = stdout
        .lines()
        .find(|line| line.contains("pcibridge state: AUTOCONFIG placed the board at"))
        .unwrap_or_else(|| {
            panic!("expected a pcibridge AUTOCONFIG-placed line; full output:\n{stdout}")
        });
    let base_str = placed_line
        .rsplit("at ")
        .next()
        .expect("line contains 'at '");
    let base = u32::from_str_radix(base_str.trim_start_matches("0x"), 16)
        .unwrap_or_else(|e| panic!("parsing base address from {base_str:?}: {e}"));
    assert!(
        base >= 0x1000_0000,
        "AUTOCONFIG should place a Zorro III board at a plausible Zorro III address, got \
         {base:#010x}"
    );
    assert!(
        stdout.contains("ConfigDev found at"),
        "expected the ConfigDev-found line -- evidence Kickstart's expansion.library adopted \
         the pcibridge board; full output:\n{stdout}"
    );
    assert!(
        !stdout.contains("no ConfigDev matched this board's manufacturer/product/address"),
        "a ConfigDev-not-matched line would mean Kickstart did NOT adopt the board; full \
         output:\n{stdout}"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_romwack_break_in_reaches_the_debugger`,
/// same `--max-frames 400` -- the break-in poll and `--serial-script`'s
/// `SEND` pacing are both frame-indexed (`service_host_serial` runs once
/// per changed frame in `fixed` mode exactly as it does in `cycle` mode),
/// so this needed no re-baselining either. Positive evidence that fixed
/// mode's per-instruction hook -- not just its line-quantized device
/// tick -- reaches parity with cycle mode's for host->guest serial
/// timing and the forced-exception path.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_romwack_break_in_reaches_the_debugger_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/serial-scripts/romwack-break-in.txt"
    );
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--cpu-speed",
        "fixed",
        "--trigger-illegal-after-frames",
        "20",
        "--serial-script",
        script,
        "--max-frames",
        "400",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("GUEST | rom-wack"),
        "expected the ROM's own rom-wack debugger banner"
    );
    assert!(
        stdout.contains("XCPT: 8000002F"),
        "expected a register dump for the forced illegal-instruction exception"
    );
}

/// `fixed`-mode sibling of `aros_68k_pair` -- AROS assets are vendored
/// in-repo (`assets/aros/PROVENANCE.md`), so unlike the Kickstart tests
/// above this runs unconditionally in CI, not gated on `--ignored`.
#[test]
fn aros_68k_pair_fixed_mode() {
    if !Path::new(AROS_MAIN).exists() || !Path::new(AROS_EXT).exists() {
        eprintln!("SKIP: AROS ROM pair not present");
        return;
    }
    let (status, stdout) = run(&[
        "--rom",
        AROS_MAIN,
        "--ext-rom",
        AROS_EXT,
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "200",
        "--max-instructions",
        "50000000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("PHASE1 HOSTED:"),
        "expected a final status line regardless of how far boot got"
    );
}

/// Determinism, demonstrated rather than assumed (CLAUDE.md: "verify
/// positively; never read absence of a complaint as success"). Runs the
/// same `fixed`-mode boot three times and asserts every one produces
/// byte-identical stdout -- not just the same final instruction/frame
/// counts, the same serial narration throughout. `fixed` mode's whole
/// reason to exist is reproducibility on a core with no cycle tables
/// (`docs/cpu-core-proposal.md` §5.2); this is the test that would fail
/// first if that claim were false (e.g. if anything in `run_guest_fixed`
/// depended on host timing, iteration order over a `HashMap`, or some
/// other source of nondeterminism `cycle` mode's own equivalent gates
/// never exercise since they never run more than once here).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn fixed_mode_boot_is_deterministic_across_repeated_runs() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let args = [
        "--rom",
        rom.as_str(),
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "500",
        "--max-instructions",
        "0",
    ];
    let (_, first) = run(&args).unwrap();
    for attempt in 2..=3 {
        let (_, output) = run(&args).unwrap();
        assert_eq!(
            output, first,
            "fixed-mode run {attempt} diverged from run 1's stdout -- fixed mode is supposed \
             to be byte-for-byte reproducible"
        );
    }
    assert!(
        first.contains("PHASE1 HOSTED:"),
        "expected a final status line"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_screenshot_shows_the_boot_screen`,
/// same `--max-frames 2600`/`--screenshot-frame 2500` -- added after a
/// real bug in `run_guest_fixed`'s first version was found and fixed
/// (`docs/deterministic-mode.md`'s "why not tick once at line end"):
/// once device time advances smoothly within a line instead of in one
/// lump sum, this boot-screen capture reaches the *same* pixel content
/// cycle mode's own test documents, at the *same* frame count.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_screenshot_shows_the_boot_screen_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let path = screenshot_path("kickstart-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "2600",
        "--max-instructions",
        "400000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "2500",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("screenshot: frame 2500"),
        "expected the capture to actually fire by frame 2500"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        ),
        "screenshots are always the renderer's full worst-case canvas"
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 2000,
        "expected Kickstart's boot picture to be drawn, got {non_background} \
         non-background pixels"
    );

    let mut colours: std::collections::HashSet<&[u8]> = std::collections::HashSet::new();
    for px in rgba.chunks(4) {
        colours.insert(px);
    }
    assert!(
        colours.len() >= 4,
        "expected a multi-colour picture from a 4-plane screen, got {} distinct colours",
        colours.len()
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_boots_from_hd_to_the_workbench_desktop`,
/// same `--max-frames 4500`/`--screenshot-frame 4000`. Measured directly:
/// this capture's non-background pixel count under `fixed` mode is
/// **13507** -- the exact figure the `cycle`-mode original's own doc
/// comment records for a healthy desktop, not merely "close".
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_boots_from_hd_to_the_workbench_desktop_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let hd = hd_image();
    if !have_fixtures(&[&hd]) {
        return;
    }
    let path = screenshot_path("kickstart-hd-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "4500",
        "--max-instructions",
        "300000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "4000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("hostblk:") && stdout.contains("read-only"),
        "expected the runner to report attaching the image read-only by default"
    );
    assert!(
        stdout.contains("screenshot: frame 4000"),
        "expected the capture to actually fire by frame 4000"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        ),
        "screenshots are always the renderer's full worst-case canvas"
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 8_000,
        "expected a drawn Workbench desktop -- title bar, window and the \
         RAM Disk and LiveWorkbench icons -- got {non_background} non-background pixels"
    );

    let mut colours: std::collections::HashSet<&[u8]> = std::collections::HashSet::new();
    for px in rgba.chunks(4) {
        colours.insert(px);
    }
    assert!(
        colours.len() >= 4,
        "expected several distinct colours over the Workbench grey, got {} \
         distinct colours",
        colours.len()
    );
}

/// `fixed`-mode sibling of `scripted_double_click_on_the_sys_icon_opens_its_drawer`,
/// same `--max-frames 4650`/`--screenshot-frame 4510` and input script.
/// Measured: **15241** non-background pixels, matching the `cycle`-mode
/// original's documented "opened drawer" figure exactly -- direct
/// evidence that `service_host_serial`/`InputScript::tick`'s frame-gated
/// scheduling (unchanged by `fixed` mode) drives the same click sequence
/// to the same visible result once device time within a line no longer
/// masks it (`docs/deterministic-mode.md`).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn scripted_double_click_on_the_sys_icon_opens_its_drawer_fixed_mode() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let script_path = std::env::temp_dir().join(format!(
        "machine-hosted-click-fixed-{}.input",
        std::process::id()
    ));
    std::fs::write(
        &script_path,
        "SLEEP 4200\nMOVE 42 73\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\n\
         SLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n",
    )
    .expect("write input script");

    let path = screenshot_path("sys-drawer-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "4510",
        "--max-frames",
        "4650",
        "--max-instructions",
        "600000000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        )
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 14_500,
        "expected the SYS drawer window opened by a scripted double-click, \
         got {non_background} non-background pixels"
    );

    let _ = std::fs::remove_file(&script_path);
}

/// `fixed`-mode sibling of
/// `scripted_typing_in_a_shell_opened_three_double_clicks_deep_is_echoed`,
/// same `--max-frames 5800`/`--screenshot-frame 5700` and input script.
/// Measured: **14073** non-background pixels, matching the `cycle`-mode
/// original's documented "typed" figure exactly.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn scripted_typing_in_a_shell_opened_three_double_clicks_deep_is_echoed_fixed_mode() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let script_path = std::env::temp_dir().join(format!(
        "machine-hosted-type-fixed-{}.input",
        std::process::id()
    ));
    std::fs::write(
        &script_path,
        "SLEEP 4200\n\
         MOVE 42 73\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n\
         MOVE 170 84\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n\
         MOVE 192 108\nSLEEP 10\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\nBUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 600\n\
         TYPE \"ECHO Hi\"\nSLEEP 30\nKEYDOWN 0x44\nSLEEP 2\nKEYUP 0x44\nSLEEP 300\n",
    )
    .expect("write input script");

    let path = screenshot_path("shell-type-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "5700",
        "--max-frames",
        "5800",
        "--max-instructions",
        "900000000",
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("EVENT_COUNT 0  EVENT_OVERFLOW 0"),
        "expected the input card's queue fully drained with no drops by the end of the run: {stdout}"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        )
    );

    let background = dominant_pixel(&rgba);
    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 14_000,
        "expected 'ECHO Hi' typed, run, and its 'Hi' echoed in the opened Shell window, \
         got {non_background} non-background pixels"
    );

    let _ = std::fs::remove_file(&script_path);
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_pciprobe_proves_the_prometheus_library_api`,
/// same `--max-frames 3000`.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched pciprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_pciprobe_proves_the_prometheus_library_api_fixed_mode() {
    let rom = kickstart_a1200();
    let hd = pciprobe_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-pciprobe-fixed-{}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--pcibridge",
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    for marker in [
        "prometheus.library: LibInit: board at ",
        "PCIB_VERSION 2 confirmed",
        "prometheus.library: found 1AF4:1041 at 00:01.0",
        "prometheus.library: 00:01.0 BAR0 -> PCI $20000000 size $004000",
        "prometheus.library: LibInit complete",
        "PCIPROBE openlibrary: PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("FAIL"),
        "expected no individual check to print FAIL -- serial log:\n{serial_log}"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_virtionet_first_packet_round_trip`,
/// same `--max-frames 3000`.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched virtionet HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_virtionet_first_packet_round_trip_fixed_mode() {
    let rom = kickstart_a1200();
    let hd = virtionet_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-virtionet-fixed-{}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--pcibridge",
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    for marker in [
        "VNETDEV: DevInit entry",
        "VNETDEV: DevInit complete, DRIVER_OK set",
        "VNETTEST opendevice: PASS",
        "VNETDEV: isr: first queue interrupt observed (device INTx via INT2)",
        "VNETTEST result: ALL PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("FAIL"),
        "expected no individual check to print FAIL -- serial log:\n{serial_log}"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_sanaconform_gates_virtionet_device`,
/// same `--max-frames 4000`.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched sanaconform HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_sanaconform_gates_virtionet_device_fixed_mode() {
    let rom = kickstart_a1200();
    let hd_fixture = sanaconform_hd_image();
    if !have_fixtures(&[&rom, &hd_fixture]) {
        return;
    }

    let hd = std::env::temp_dir().join(format!(
        "machine-hosted-sanaconform-fixed-{}.hdf",
        std::process::id()
    ));
    std::fs::copy(&hd_fixture, &hd).unwrap_or_else(|e| panic!("copy {hd_fixture} -> {hd:?}: {e}"));
    let hd = hd.to_str().unwrap().to_string();

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-sanaconform-fixed-{}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--hostblk-writable",
        "--cpu-speed",
        "fixed",
        "--pcibridge",
        "--max-frames",
        "4000",
        "--max-instructions",
        "2500000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    let log = xdftool_read(&hd, "sanaconform.log");
    eprintln!("SYS:sanaconform.log:\n{log}");

    for marker in [
        "SanaConform: probing virtionet.device unit 0",
        "OpenDevice: OK (Rev 2/3/7 buffer/DMA hooks all accepted without error --",
        "CONFIG: configured with the driver's own factory address",
        "S2_ONLINE: OK",
        "S2_DEVICEQUERY: MTU=1500 BPS=1000000000 HardwareType=1",
        "Station address: 02:6d:36:4b:00:01",
    ] {
        assert!(
            log.contains(marker),
            "expected SYS:sanaconform.log to contain {marker:?} -- log:\n{log}"
        );
    }

    let _ = std::fs::remove_file(&hd);
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_rtg_workbench_desktop_is_grey_not_blank_or_corrupt`,
/// same `--max-frames 5200`/`--screenshot-frame 5000`.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_rtg_workbench_desktop_is_grey_not_blank_or_corrupt_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let hd = hd_image();
    if !have_fixtures(&[&hd]) {
        return;
    }
    let path = screenshot_path("kickstart-rtg-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--graphics",
        "--max-frames",
        "5200",
        "--max-instructions",
        "3000000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "5000",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("screenshot: frame 5000"),
        "expected the capture to actually fire by frame 5000"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (640, 480),
        "an RTG screenshot's dimensions come from the driver-programmed mode"
    );

    let background = dominant_pixel(&rgba);
    assert_eq!(
        (background[0], background[1]),
        (background[1], background[2]),
        "expected a neutral grey background (equal R/G/B), got {background:?}"
    );

    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background > 8_000,
        "expected a drawn RTG Workbench desktop, got {non_background} non-background pixels"
    );
}

/// `fixed`-mode sibling of `aros_68k_screenshot_shows_boot_screen_content_without_boot_media`,
/// same `--max-frames 500`/`--screenshot-frame 400`. Like its original,
/// this runs unconditionally (AROS assets are vendored in-repo), not
/// gated on `--ignored`.
#[test]
fn aros_68k_screenshot_shows_boot_screen_content_without_boot_media_fixed_mode() {
    assert!(
        Path::new(AROS_MAIN).exists() && Path::new(AROS_EXT).exists(),
        "AROS ROM pair is vendored in-repo (assets/aros/) and must be present"
    );
    let path = screenshot_path("aros-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        AROS_MAIN,
        "--ext-rom",
        AROS_EXT,
        "--cpu-speed",
        "fixed",
        "--max-frames",
        "500",
        "--max-instructions",
        "300000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "400",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    assert!(
        stdout.contains("screenshot: frame 400"),
        "expected the capture to actually fire by frame 400"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (
            machine_core::display::MAX_WIDTH as u32,
            machine_core::display::MAX_HEIGHT as u32
        )
    );
    let background = dominant_pixel(&rgba);
    let distinct_from_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        distinct_from_background > 2_000,
        "expected the AROS boot-logo screen to draw real content \
         (got {distinct_from_background} non-background pixels) -- see \
         this test's doc comment"
    );
    let distinct_colours = rgba
        .chunks(4)
        .map(|px| <[u8; 4]>::try_from(px).unwrap())
        .collect::<std::collections::HashSet<_>>()
        .len();
    assert!(
        distinct_colours >= 8,
        "expected the boot logo's 16-colour palette to show up as many \
         distinct colours (got {distinct_colours})"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_romwack_break_in_reaches_the_debugger_over_tcp`,
/// same `--max-frames 500`, `--trigger-illegal-after-frames 20` and
/// `--serial-tcp` flood-DEL break-in. Not covered by the plain
/// `--serial-script` romwack sibling above: this exercises the
/// `--serial-tcp` bridge itself (a separate host->guest path from
/// `--serial-script`) under `fixed` mode.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_romwack_break_in_reaches_the_debugger_over_tcp_fixed_mode() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }

    let mut child = Command::new(env!("CARGO_BIN_EXE_machine-hosted"))
        .args([
            "--rom",
            &rom,
            "--cpu-speed",
            "fixed",
            "--trigger-illegal-after-frames",
            "20",
            "--serial-tcp",
            "127.0.0.1:0",
            "--max-frames",
            "500",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn machine-hosted");

    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));

    // `run.rs`'s own diag line for a bound `--serial-tcp` listener:
    // "host  | serial-tcp: listening on 127.0.0.1:<port> -- ...". Read
    // lines until it shows up rather than guessing a port ourselves --
    // `:0` above means the OS chose it.
    let mut addr = None;
    let mut lines = Vec::new();
    for _ in 0..200 {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).expect("read child stdout");
        assert!(
            n > 0,
            "child exited before printing its --serial-tcp address"
        );
        let line = line.trim_end().to_string();
        if let Some(rest) = line.strip_prefix("host  | serial-tcp: listening on ") {
            let addr_str = rest.split(" --").next().unwrap_or(rest).trim();
            addr = Some(addr_str.to_string());
            lines.push(line);
            break;
        }
        lines.push(line);
    }
    let addr = addr.expect("never saw the --serial-tcp listening address in stdout");
    eprintln!("connecting to {addr}");

    let mut client = TcpStream::connect(&addr).expect("connect to --serial-tcp bridge");
    client
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    // As many DELs as `romwack-break-in.txt` sends, and no more: see there.
    client.write_all(&[0x7f; 8]).expect("send DEL");

    // Read the rest of the child's output until it exits (bounded by
    // `--max-frames 500` above regardless of whether the break-in
    // lands), collecting every line for the same assertions the
    // `--serial-script` sibling test makes.
    loop {
        let mut line = String::new();
        match stdout.read_line(&mut line) {
            Ok(0) => break, // EOF: child closed stdout (exiting)
            Ok(_) => lines.push(line.trim_end().to_string()),
            Err(_) => break,
        }
    }
    let status = child.wait().expect("wait for machine-hosted");

    let stdout_text = lines.join("\n");
    eprintln!("exit: {status:?}");
    eprintln!("{stdout_text}");
    assert!(
        stdout_text.contains("GUEST | rom-wack"),
        "expected the ROM's own rom-wack debugger banner, reached over --serial-tcp"
    );
    assert!(
        stdout_text.contains("XCPT: 8000002F"),
        "expected a register dump for the forced illegal-instruction exception"
    );
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_workbench_renders_through_the_rtgboard_card_driver`,
/// same `--max-frames 5200`/`--screenshot-frame 5000`. Not previously
/// re-run under `fixed` mode -- see `docs/deterministic-mode.md`'s
/// "Which gates were re-baselined" for why this and the other three
/// combination gates below were expected, not yet verified, to pass.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched rtgboard HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_workbench_renders_through_the_rtgboard_card_driver_fixed_mode() {
    let rom = kickstart_a1200();
    let hd = rtgboard_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let path = screenshot_path("kickstart-rtgboard-fixed-mode");
    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-kickstart-rtgboard-fixed-mode-{}.serial.log",
        std::process::id()
    ));

    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--rtgboard",
        "640x480",
        "--rtgboard-format",
        "rgb565",
        "--max-frames",
        "5200",
        "--max-instructions",
        "3000000000",
        "--screenshot",
        path.to_str().unwrap(),
        "--screenshot-frame",
        "5000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("screenshot: frame 5000"),
        "expected the capture to actually fire by frame 5000"
    );

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));
    for marker in [
        "rtgboard: FindCard: board at",
        "rtgboard: InitCard: rtg.library version",
        "rtgboard: SetGC 640x480 committed: APPLIED",
        "rtgboard: SetPanning: offset 0x0 committed: APPLIED",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the driver's serial narration to contain {marker:?}; \
             see this test's doc comment for the full expected chain -- \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("committed: REJECTED"),
        "expected no rejected mode/panning commit -- a REJECTED commit here \
         usually means --rtgboard-format rgb565 was dropped or the catalog/ \
         proposal match broke; see this test's doc comment. serial log:\n{serial_log}"
    );

    let (width, height, rgba) = decode_png(&path);
    assert_eq!(
        (width, height),
        (640, 480),
        "an RTG screenshot's dimensions come from the driver-programmed \
         mode -- (752, 576) here would mean SetGC never committed and the \
         capture fell back to the planar path; see this test's doc comment"
    );

    let background = dominant_pixel(&rgba);
    let channels = [background[0], background[1], background[2]];
    let max = *channels.iter().max().unwrap();
    let min = *channels.iter().min().unwrap();
    assert!(
        max - min <= 8,
        "expected a neutral-ish grey background (R/G/B within 8 of each \
         other, allowing for RGB565's 5/6/5-bit quantization), got \
         {background:?} -- see the original test's doc comment for the \
         CLUT-trap failure mode this guards against"
    );
    assert!(
        (120..200).contains(&background[0]),
        "expected a mid-grey Workbench background, got {background:?} \
         (measured on the cycle-mode fixture: [173, 170, 173, 255])"
    );

    let non_background = rgba.chunks(4).filter(|px| *px != background).count();
    assert!(
        non_background >= 20_000,
        "expected the real Workbench desktop through the rtgboard driver, \
         got {non_background} non-background pixels -- 13,637 would mean \
         the FakeNativeModes/CLUT trap fired instead; see the original \
         test's doc comment"
    );

    let mut colours: std::collections::HashSet<&[u8]> = std::collections::HashSet::new();
    for px in rgba.chunks(4) {
        colours.insert(px);
    }
    assert!(
        colours.len() <= 10,
        "expected a clean few-colour Workbench desktop, got {} distinct \
         colours -- the CLUT-broken screen measured 21; see the original \
         test's doc comment",
        colours.len()
    );

    let _ = std::fs::remove_file(&serial_log_path);
}

/// `fixed`-mode sibling of `scripted_pointer_and_double_click_work_on_the_rtgboard_rtg_screen`,
/// same `--max-frames 5700`/`--screenshot-frame 5200`/`--screenshot-every 220`
/// and input script.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched rtgboard HDF on disk; run with --ignored"]
fn scripted_pointer_and_double_click_work_on_the_rtgboard_rtg_screen_fixed_mode() {
    let rom = kickstart_a1200();
    let hd = rtgboard_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let script_path = std::env::temp_dir().join(format!(
        "machine-hosted-rtgboard-pointer-fixed-mode-{}.input",
        std::process::id()
    ));
    std::fs::write(
        &script_path,
        "SLEEP 5100\n\
         MOVE 100 100\nSLEEP 150\n\
         MOVE 500 380\nSLEEP 200\n\
         MOVE 42 73\nSLEEP 10\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n",
    )
    .expect("write input script");

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-rtgboard-pointer-fixed-mode-{}.serial.log",
        std::process::id()
    ));

    let base_path = screenshot_path("rtgboard-pointer-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--cpu-speed",
        "fixed",
        "--rtgboard",
        "640x480",
        "--rtgboard-format",
        "rgb565",
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        base_path.to_str().unwrap(),
        "--screenshot-frame",
        "5200",
        "--screenshot-every",
        "220",
        "--max-frames",
        "5700",
        "--max-instructions",
        "4200000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("screenshot: frame 5640"),
        "expected the final --screenshot-every capture to actually fire by frame 5640"
    );

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));
    for marker in [
        "rtgboard: FindCard: board at",
        "rtgboard: InitCard: rtg.library version",
        "rtgboard: SetGC 640x480 committed: APPLIED",
        "rtgboard: SetPanning: offset 0x0 committed: APPLIED",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the driver's serial narration to contain {marker:?}; \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("committed: REJECTED"),
        "expected no rejected mode/panning commit; serial log:\n{serial_log}"
    );

    assert!(
        stdout.contains("MouseX 42  MouseY 73"),
        "expected IntuitionBase->MouseX/MouseY to read back exactly (42, 73) \
         on this RTG screen, un-doubled -- see the original test's doc comment: {stdout}"
    );

    assert!(
        stdout.contains("EVENT_COUNT 0  EVENT_OVERFLOW 0"),
        "expected the input card's queue fully drained with no drops by the end of the run: {stdout}"
    );

    let capture1 = base_path.with_file_name(format!(
        "{}-005200.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture2 = base_path.with_file_name(format!(
        "{}-005420.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture3 = base_path.with_file_name(format!(
        "{}-005640.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));

    let (width1, height1, rgba1) = decode_png(&capture1);
    let (width2, height2, rgba2) = decode_png(&capture2);
    let (width3, height3, rgba3) = decode_png(&capture3);
    for (width, height) in [(width1, height1), (width2, height2), (width3, height3)] {
        assert_eq!(
            (width, height),
            (640, 480),
            "an RTG screenshot's dimensions come from the driver-programmed mode"
        );
    }

    red_pointer_pixels(width1, &rgba1, 100, 100);
    red_pointer_pixels(width2, &rgba2, 500, 380);
    red_pointer_pixels(width3, &rgba3, 42, 73);

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let white3 = rgba3.chunks(4).filter(|px| *px == WHITE).count();
    let black3 = rgba3.chunks(4).filter(|px| *px == BLACK).count();
    assert!(
        white3 >= 11_000,
        "expected the SYS drawer's white furniture on capture 3, got {white3} \
         white pixels -- 9,093 would mean the closed desktop (click opened \
         nothing); see the original test's doc comment"
    );
    assert!(
        black3 >= 9_500,
        "expected the SYS drawer's black furniture/text on capture 3, got \
         {black3} black pixels -- 6,599 would mean the closed desktop (click \
         opened nothing); see the original test's doc comment"
    );

    let white1 = rgba1.chunks(4).filter(|px| *px == WHITE).count();
    assert!(
        white1 < 11_000,
        "expected capture 1's closed-desktop white count (measured 9,093) to \
         sit below the open-drawer floor used above, as a control showing \
         that floor genuinely discriminates within this same run -- got \
         {white1}"
    );

    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&serial_log_path);
}

/// `fixed`-mode sibling of `kickstart_3_2_2_a1200_boots_unattended_to_rtg_workbench_with_input_storage_network`,
/// same `--max-frames 5700`/`--screenshot-frame 5200`/`--screenshot-every 220`
/// and input script. Never boots the checked-in fixture directly -- the
/// guest writes `SYS:unattended-boot.txt` onto it, so this uses its own
/// fresh copy (same pattern as the original, and as the `--hostblk-writable`
/// sanaconform sibling above).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched unattended HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_boots_unattended_to_rtg_workbench_with_input_storage_network_fixed_mode() {
    let rom = kickstart_a1200();
    let hd_fixture = unattended_hd_image();
    if !have_fixtures(&[&rom, &hd_fixture]) {
        return;
    }

    let hd = std::env::temp_dir().join(format!(
        "machine-hosted-unattended-fixed-mode-{}.hdf",
        std::process::id()
    ));
    std::fs::copy(&hd_fixture, &hd).unwrap_or_else(|e| panic!("copy {hd_fixture} -> {hd:?}: {e}"));
    let hd = hd.to_str().unwrap().to_string();

    let script_path = std::env::temp_dir().join(format!(
        "machine-hosted-unattended-fixed-mode-{}.input",
        std::process::id()
    ));
    std::fs::write(
        &script_path,
        "SLEEP 5100\n\
         MOVE 100 100\nSLEEP 150\n\
         MOVE 500 380\nSLEEP 200\n\
         MOVE 42 73\nSLEEP 10\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 5\n\
         BUTTONDOWN LEFT\nBUTTONUP LEFT\nSLEEP 300\n",
    )
    .expect("write input script");

    let serial_log_path = std::env::temp_dir().join(format!(
        "machine-hosted-unattended-fixed-mode-{}.serial.log",
        std::process::id()
    ));

    let base_path = screenshot_path("unattended-fixed-mode");
    let (status, stdout) = run(&[
        "--rom",
        &rom,
        "--hostblk",
        &hd,
        "--hostblk-writable",
        "--cpu-speed",
        "fixed",
        "--pcibridge",
        "--rtgboard",
        "640x480",
        "--rtgboard-format",
        "rgb565",
        "--input-script",
        script_path.to_str().unwrap(),
        "--screenshot",
        base_path.to_str().unwrap(),
        "--screenshot-frame",
        "5200",
        "--screenshot-every",
        "220",
        "--max-frames",
        "5700",
        "--max-instructions",
        "5000000000",
        "--serial-log",
        serial_log_path.to_str().unwrap(),
        "--inspect",
    ])
    .unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");

    assert!(
        stdout.contains("screenshot: frame 5640"),
        "expected the final --screenshot-every capture to actually fire by frame 5640"
    );

    let serial_log = std::fs::read_to_string(&serial_log_path)
        .unwrap_or_else(|e| panic!("read serial log {serial_log_path:?}: {e}"));

    for marker in [
        "rtgboard: FindCard: board at",
        "rtgboard: InitCard: rtg.library version",
        "rtgboard: SetGC 640x480 committed: APPLIED",
        "rtgboard: SetPanning: offset 0x0 committed: APPLIED",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the driver's serial narration to contain {marker:?}; \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains("committed: REJECTED"),
        "expected no rejected mode/panning commit; serial log:\n{serial_log}"
    );

    for marker in [
        "VNETDEV: DevInit entry",
        "VNETDEV: DevInit: capabilities common ",
        "VNETDEV: DevInit: features negotiated (VERSION_1, NET_F_MAC)",
        "VNETDEV: DevInit: MAC 02:6D:36:4B:00:01",
        "VNETDEV: DevInit complete, DRIVER_OK set",
        "VNETTEST opendevice: PASS",
        "VNETTEST tx frame: dst FF:FF:FF:FF:FF:FF ethertype $88B5 payload \"M68KVNET-TX-0001\" (16 bytes)",
        "VNETDEV: isr: first queue interrupt observed (device INTx via INT2)",
        "VNETTEST cmd_read: PASS received frame ethertype $88B5 payload \"M68KVNET-RX-REPLY-0001\" (22 bytes)",
        "VNETTEST result: ALL PASS",
    ] {
        assert!(
            serial_log.contains(marker),
            "expected the serial narration to contain {marker:?} -- \
             serial log:\n{serial_log}"
        );
    }
    assert!(
        !serial_log.contains(" FAIL"),
        "expected no failing check anywhere in the serial log:\n{serial_log}"
    );

    let expected_frame_hex = "ff ff ff ff ff ff 02 6d 36 4b 00 01 88 b5 4d 36 \
        38 4b 56 4e 45 54 2d 54 58 2d 30 30 30 31 00 00 00 00 00 00 00 00 00 \
        00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00";
    assert!(
        stdout.contains("pcibridge net harness: 1 frame(s) transmitted by the guest"),
        "expected --inspect to report exactly one transmitted frame:\n{stdout}"
    );
    assert!(
        stdout.contains(&format!("frame 0: 60 byte(s): {expected_frame_hex}")),
        "expected the recorded frame's exact bytes:\n{stdout}"
    );

    assert!(
        stdout.contains("MouseX 42  MouseY 73"),
        "expected IntuitionBase->MouseX/MouseY to read back exactly (42, 73) \
         on this RTG screen, un-doubled: {stdout}"
    );
    assert!(
        stdout.contains("EVENT_COUNT 0  EVENT_OVERFLOW 0"),
        "expected the input card's queue fully drained with no drops by the end of the run: {stdout}"
    );

    let capture1 = base_path.with_file_name(format!(
        "{}-005200.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture2 = base_path.with_file_name(format!(
        "{}-005420.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));
    let capture3 = base_path.with_file_name(format!(
        "{}-005640.png",
        base_path.file_stem().unwrap().to_string_lossy()
    ));

    let (width1, height1, rgba1) = decode_png(&capture1);
    let (width2, height2, rgba2) = decode_png(&capture2);
    let (width3, height3, rgba3) = decode_png(&capture3);
    for (width, height) in [(width1, height1), (width2, height2), (width3, height3)] {
        assert_eq!(
            (width, height),
            (640, 480),
            "an RTG screenshot's dimensions come from the driver-programmed mode"
        );
    }

    red_pointer_pixels(width1, &rgba1, 100, 100);
    red_pointer_pixels(width2, &rgba2, 500, 380);
    red_pointer_pixels(width3, &rgba3, 42, 73);

    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let white3 = rgba3.chunks(4).filter(|px| *px == WHITE).count();
    let black3 = rgba3.chunks(4).filter(|px| *px == BLACK).count();
    assert!(
        white3 >= 11_000,
        "expected the SYS drawer's white furniture on capture 3, got {white3} \
         white pixels -- 9,093 would mean the closed desktop (click opened \
         nothing); see the original test's doc comment"
    );
    assert!(
        black3 >= 9_500,
        "expected the SYS drawer's black furniture/text on capture 3, got \
         {black3} black pixels -- 6,599 would mean the closed desktop (click \
         opened nothing); see the original test's doc comment"
    );

    let white1 = rgba1.chunks(4).filter(|px| *px == WHITE).count();
    assert!(
        white1 < 11_000,
        "expected capture 1's closed-desktop white count (measured 9,093) to \
         sit below the open-drawer floor used above, as a control showing \
         that floor genuinely discriminates within this same run -- got \
         {white1}"
    );

    let log = xdftool_read(&hd, "unattended-boot.txt");
    assert!(
        log.contains("UNATTENDED-BOOT-STORAGE-OK"),
        "expected SYS:unattended-boot.txt to contain UNATTENDED-BOOT-STORAGE-OK -- log:\n{log}"
    );

    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&serial_log_path);
    let _ = std::fs::remove_file(&hd);
}

/// The direct-map gate for the debug-profile suite (`docs/direct-mapping.md`,
/// "Default policy"): `--direct-map auto` resolves to *off* under the
/// debug profile `cargo test` builds this binary with, so without this
/// test the `--ignored` suite would stop exercising the direct map end
/// to end the moment that default landed. This forces it on and off
/// over the same `fixed`-mode boot (with the HD image attached, so
/// AUTOCONFIG places fast RAM's board and hostblk's and the map's
/// placement-driven rebuild actually runs) and asserts the narration is
/// byte-identical apart from the `direct-map:` diag line itself -- the
/// map is supposed to be invisible to guest-visible behaviour, and this
/// is the differential that catches it the day it is not.
#[test]
#[ignore = "requires user-supplied Kickstart ROM + HD image on disk; run with --ignored"]
fn fixed_mode_boot_is_identical_with_direct_map_forced_on() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let run_with = |mode: &str| {
        let (_, output) = run(&[
            "--rom",
            rom.as_str(),
            "--hostblk",
            hd.as_str(),
            "--cpu-speed",
            "fixed",
            "--max-frames",
            "500",
            "--max-instructions",
            "0",
            "--direct-map",
            mode,
        ])
        .unwrap();
        assert!(
            output.contains(&format!("direct-map: {mode}")),
            "expected the loud direct-map diag line for mode '{mode}' -- output:\n{output}"
        );
        // Drop the one line that legitimately differs between the two
        // modes (the diag line naming the decision), keep everything
        // else for the byte-for-byte comparison.
        output
            .lines()
            .filter(|l| !l.contains("direct-map:"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let on = run_with("on");
    let off = run_with("off");
    assert_eq!(
        on, off,
        "a fixed-mode boot must narrate identically with the direct map forced on and off \
         (excluding the direct-map diag line itself)"
    );
    assert!(
        on.contains("PHASE1 HOSTED:"),
        "expected a final status line"
    );
}

/// `docs/cpu-core-proposal.md` §5.3's record/replay lockstep
/// (`docs/replay-log.md`): the self-replay gate (record a real boot,
/// replay it, expect zero divergence) plus a log-corruption helper the
/// five seeded-divergence tests below build on. A small binary parser for
/// this crate's own `replay::Event` wire format (`crate::replay` in
/// `src/replay.rs`) -- duplicated here deliberately rather than exposed
/// from the library, since a test that could corrupt a log via the
/// *encoder* it also decodes with would not be testing anything: this
/// parser only needs to find event boundaries and byte-patch inside them,
/// which does not require sharing code with the real (de)serializer.
mod replay_gate {
    use super::*;

    /// Header layout, `src/replay.rs`'s `LogWriter`/`Header`: magic(8) +
    /// version(4) + instructions_per_line(4) + rom_hash(8) +
    /// chip_ram_size(4) + fast_ram_size(4) + initial_table(65536, one
    /// byte per 64 KiB page, `PAGE_COUNT` = 2^32/2^16).
    const HEADER_LEN: usize = 8 + 4 + 4 + 8 + 4 + 4 + 65536;

    const TAG_IO_READ: u8 = 1;
    const TAG_IO_WRITE: u8 = 2;
    const TAG_IPL_CHANGE: u8 = 3;
    const TAG_DEVICE_WRITE: u8 = 4;
    const TAG_CLASSIFICATION_TRANSITION: u8 = 5;
    const TAG_CHECKPOINT: u8 = 6;
    const TAG_END: u8 = 0xFF;

    /// One event's `(tag, start, end)` byte range within the log,
    /// `start` at the tag byte, `end` exclusive.
    fn parse_events(data: &[u8]) -> Vec<(u8, usize, usize)> {
        let mut events = Vec::new();
        let mut pos = HEADER_LEN;
        while pos < data.len() {
            let tag = data[pos];
            let payload_start = pos + 1;
            let reclen: usize = match tag {
                TAG_IO_READ | TAG_IO_WRITE => 8 + 4 + 1 + 4,
                TAG_IPL_CHANGE => 8 + 1,
                TAG_DEVICE_WRITE => {
                    let len_off = payload_start + 8 + 4;
                    let len =
                        u32::from_be_bytes(data[len_off..len_off + 4].try_into().unwrap()) as usize;
                    8 + 4 + 4 + len
                }
                TAG_CLASSIFICATION_TRANSITION => 8 + 65536,
                TAG_CHECKPOINT => 8 + 70,
                TAG_END => 8 + 8 + 70 + 8 + 8, // + chip_ram_digest + fast_ram_digest (RAM-digest rework)
                other => panic!("replay_gate::parse_events: unknown tag {other:#04x} at {pos}"),
            };
            let end = payload_start + reclen;
            events.push((tag, pos, end));
            pos = end;
        }
        events
    }

    /// The `n`-th (0-indexed) event of `tag`, panicking if there aren't
    /// that many -- every seeded test below asserts its target actually
    /// exists before corrupting it, rather than silently operating on an
    /// empty match.
    fn nth(events: &[(u8, usize, usize)], tag: u8, n: usize) -> (usize, usize) {
        events
            .iter()
            .filter(|(t, _, _)| *t == tag)
            .nth(n)
            .map(|&(_, s, e)| (s, e))
            .unwrap_or_else(|| panic!("no {n}-th event of tag {tag:#04x} in this log"))
    }

    pub struct Log {
        pub bytes: Vec<u8>,
    }

    impl Log {
        pub fn read(path: &Path) -> Self {
            Log {
                bytes: std::fs::read(path).unwrap_or_else(|e| panic!("read {path:?}: {e}")),
            }
        }

        pub fn write(&self, path: &Path) {
            std::fs::write(path, &self.bytes).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        }

        fn events(&self) -> Vec<(u8, usize, usize)> {
            parse_events(&self.bytes)
        }

        /// Case (a): perturb one logged Io-read *value* (the low 4 bytes
        /// of an `IoRead` record) -- an Io-read's value is never itself
        /// asserted against anything on replay (it *is* the ground
        /// truth the player returns), so detection can only come from a
        /// later observable effect: the corrupted value changing guest
        /// control flow enough to shift a subsequent I/O access's own
        /// address/ordinal, which the very next `IoRead`/`IoWrite`
        /// compare then catches. `n` selects which `IoRead` (0-indexed);
        /// picking one that the guest actually branches on (a register
        /// poll, not a discarded read) is what makes this observable --
        /// see this test's own doc comment on how `n` was chosen.
        pub fn perturb_io_read_value(&self, n: usize) -> Log {
            let mut bytes = self.bytes.clone();
            let (_, end) = nth(&self.events(), TAG_IO_READ, n);
            for b in &mut bytes[end - 4..end] {
                *b ^= 0xFF;
            }
            Log { bytes }
        }

        /// Case (b): drop the `n`-th `IplChange` event entirely.
        pub fn drop_ipl_change(&self, n: usize) -> Log {
            let mut bytes = self.bytes.clone();
            let (start, end) = nth(&self.events(), TAG_IPL_CHANGE, n);
            bytes.drain(start..end);
            Log { bytes }
        }

        /// Case (c): flip one byte inside the `n`-th `DeviceWrite`
        /// event's data payload (not its `addr`/`ordinal`/`len` header
        /// fields) -- a corrupted byte the replayed guest later reads
        /// back and acts on.
        pub fn flip_device_write_byte(&self, n: usize) -> Log {
            let mut bytes = self.bytes.clone();
            let (start, _) = nth(&self.events(), TAG_DEVICE_WRITE, n);
            let payload_start = start + 1 + 8 + 4 + 4; // tag + ordinal + addr + len
            bytes[payload_start] ^= 0xFF;
            Log { bytes }
        }

        /// Case (d): drop the `n`-th `ClassificationTransition` event.
        pub fn drop_classification_transition(&self, n: usize) -> Log {
            let mut bytes = self.bytes.clone();
            let (start, end) = nth(&self.events(), TAG_CLASSIFICATION_TRANSITION, n);
            bytes.drain(start..end);
            Log { bytes }
        }

        /// Case (e): drop a `DeviceWrite` event whose target address lies
        /// in chip RAM (`< 0x0020_0000`) -- the blitter's own synchronous
        /// writes, as opposed to hostblk/pktport/pcibridge DMA (which in
        /// this test's configuration lands in fast RAM, `>= 0x4000_0000`).
        /// `from_end` counts backwards from the *last* chip-RAM
        /// `DeviceWrite` (`0` = the last one, `1` = second-to-last, ...):
        /// an early span is frequently overwritten by a later legitimate
        /// blit before the recording ends, which erases the evidence a
        /// whole-RAM digest at End would otherwise catch -- see this
        /// test's own doc comment for why the *last* span, not an
        /// arbitrary one, is what makes detection reliable.
        pub fn drop_nth_chip_ram_device_write_from_end(&self, from_end: usize) -> Log {
            let mut bytes = self.bytes.clone();
            let events = self.events();
            let chip_writes: Vec<(usize, usize)> = events
                .iter()
                .filter(|(t, _, _)| *t == TAG_DEVICE_WRITE)
                .filter_map(|&(_, start, end)| {
                    let addr_off = start + 1 + 8;
                    let addr =
                        u32::from_be_bytes(bytes[addr_off..addr_off + 4].try_into().unwrap());
                    (addr < 0x0020_0000).then_some((start, end))
                })
                .collect();
            let n = chip_writes
                .len()
                .checked_sub(1 + from_end)
                .unwrap_or_else(|| {
                    panic!(
                        "only {} chip-RAM DeviceWrite events in this log, cannot count {from_end} \
                         back from the end",
                        chip_writes.len()
                    )
                });
            let (start, end) = chip_writes[n];
            bytes.drain(start..end);
            Log { bytes }
        }
    }

    /// Records a short `fixed`-mode HD boot to a fresh temp log, returning
    /// its path. `frames` controls both the recording's `--max-frames`
    /// and (implicitly, via `--replay` reading the whole log) the
    /// replay's own extent -- the player has no `--max-frames` of its own
    /// (`docs/replay-log.md`: replay is bounded by the log, not by a
    /// frame count).
    pub fn record(
        rom: &str,
        hd: &str,
        frames: u64,
        name: &str,
        checkpoint_interval: Option<u64>,
    ) -> (std::path::PathBuf, String) {
        record_with(rom, hd, frames, name, checkpoint_interval, &[])
    }

    /// [`record`] with extra command-line arguments.
    pub fn record_with(
        rom: &str,
        hd: &str,
        frames: u64,
        name: &str,
        checkpoint_interval: Option<u64>,
        extra: &[&str],
    ) -> (std::path::PathBuf, String) {
        let log_path = std::env::temp_dir().join(format!(
            "machine-hosted-replay-{name}-{}.log",
            std::process::id()
        ));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_machine-hosted"));
        cmd.args([
            "--rom",
            rom,
            "--hostblk",
            hd,
            "--cpu-speed",
            "fixed",
            "--max-frames",
            &frames.to_string(),
            "--max-instructions",
            "0",
            "--record",
            log_path.to_str().unwrap(),
        ]);
        cmd.args(extra);
        if let Some(interval) = checkpoint_interval {
            cmd.env("REPLAY_CHECKPOINT_INTERVAL", interval.to_string());
        }
        let output = cmd.output().expect("spawn machine-hosted --record");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        // Exit code 1 (`Outcome::LimitReached`) is the *expected* outcome
        // here -- the recording deliberately runs to `--max-frames`, not
        // to a clean halt -- so this only rejects a genuine setup error
        // (3) or an unexpected wedge (2), not a bounded, successful
        // recording. The `record:` event-count line is the actual proof
        // the recording worked.
        let exit_code = output.status.code().unwrap_or(-1);
        assert!(
            exit_code == 0 || exit_code == 1,
            "recording failed: exit {exit_code}\n{stdout}",
        );
        assert!(
            stdout.contains("record:") && stdout.contains("classification-transitions"),
            "recording run did not print its own event-count summary:\n{stdout}"
        );
        (log_path, stdout)
    }

    /// Replays `log_path` against the same ROM/HD, returning
    /// `(exit_success, stdout)`.
    pub fn replay(rom: &str, hd: &str, log_path: &Path) -> (bool, String) {
        replay_with(rom, hd, log_path, &[])
    }

    /// [`replay`] with extra command-line arguments.
    pub fn replay_with(rom: &str, hd: &str, log_path: &Path, extra: &[&str]) -> (bool, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_machine-hosted"))
            .args([
                "--rom",
                rom,
                "--hostblk",
                hd,
                "--cpu-speed",
                "fixed",
                "--max-frames",
                "0",
                "--max-instructions",
                "0",
                "--replay",
                log_path.to_str().unwrap(),
            ])
            .args(extra)
            .output()
            .expect("spawn machine-hosted --replay");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }
}

/// The self-replay gate (`docs/cpu-core-proposal.md` §5.3's C1 slice,
/// `docs/replay-log.md`): record a real 500-frame HD boot under `--cpu-
/// speed fixed`, confirm the recording run still reaches the same
/// narration milestone an unrecorded `fixed`-mode boot does (the overlay-
/// cleared marker), then replay the log and assert the player's own
/// "clean" success line with zero divergences.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn record_replay_self_replay_gate() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }

    let (log_path, recording_stdout) = replay_gate::record(&rom, &hd, 500, "self-replay", None);
    assert!(
        recording_stdout.contains("PHASE1 HOSTED: reached overlay-cleared"),
        "recording run did not reach the overlay-cleared milestone:\n{recording_stdout}"
    );
    assert!(
        recording_stdout.contains("record:")
            && recording_stdout.contains("classification-transitions"),
        "recording run did not print its own event-count summary:\n{recording_stdout}"
    );

    let (ok, replay_stdout) = replay_gate::replay(&rom, &hd, &log_path);
    eprintln!("{replay_stdout}");
    assert!(
        ok,
        "replay of an uncorrupted log must succeed (exit 0):\n{replay_stdout}"
    );
    assert!(
        replay_stdout.contains("REPLAY CLEAN") && replay_stdout.contains("zero divergences"),
        "expected the player's clean-replay success line:\n{replay_stdout}"
    );
}

/// Lockstep of the project's own core against m68k-rs
/// (`docs/cpu-core-c2.md`): m68k-rs records a 500-frame HD boot, `vp`
/// replays it. Every device access must match in order, address, width and
/// value, and all registers and SR must match every 10,000 instructions.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn vp_core_replays_an_m68k_rs_boot() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let (log_path, _) = replay_gate::record_with(
        &rom,
        &hd,
        500,
        "vp-lockstep",
        Some(10_000),
        &["--cpu-core", "m68k-rs"],
    );
    for jit in WITH_AND_WITHOUT_JIT {
        let core = ["--cpu-core", "vp", "--jit", jit];
        let (ok, out) = replay_gate::replay_with(&rom, &hd, &log_path, &core);
        eprintln!("{out}");
        assert!(ok, "vp diverged from m68k-rs, --jit {jit}:\n{out}");
        assert!(
            out.contains("REPLAY CLEAN") && out.contains("zero divergences"),
            "expected the player's clean-replay success line:\n{out}"
        );
        // Proof that it was `vp` that ran.
        assert!(out.contains("cpu-core vp:"), "{out}");
        // Proof that the image's 68040.library had turned translation on.
        assert!(out.contains("TC=0x8000"), "{out}");
        assert_mostly_native(jit, &out);
    }
    let _ = std::fs::remove_file(&log_path);
}

const HAS_JIT: bool = cfg!(any(target_arch = "aarch64", target_arch = "x86_64"));
/// What `--jit` can be on this host.
const WITH_AND_WITHOUT_JIT: &[&str] = if HAS_JIT { &["off", "on"] } else { &["off"] };

/// With `--jit on`, that native code ran at least four of five instructions of a replay.
fn assert_mostly_native(jit: &str, out: &str) {
    let number = |after: &str| {
        let rest = out.split_once(after).unwrap_or_else(|| panic!("{out}")).1;
        let digits = rest.split(|c: char| !c.is_ascii_digit()).next();
        digits.unwrap().parse::<u64>().unwrap()
    };
    if jit == "on" {
        let (native, all) = (number(", instructions: "), number("zero divergences) -- "));
        assert!(native > all / 5 * 4, "{native} of {all}:\n{out}");
    } else {
        assert!(!out.contains("jit:"), "{out}");
    }
}

/// The default run (`--cpu-speed max`, `vp`) shows all that the guest
/// writes to its serial port, however fast it does.
///
/// In that mode 100 frames are two seconds and no number of instructions, and a
/// loaded host running a debug build gets less done in them. So it has eight
/// seconds to write what `fixed` writes in 100 frames, and may write more.
#[test]
fn aros_serial_output_is_complete_by_default() {
    let guest_lines = |frames: &str, extra: &[&str]| {
        let mut args = vec!["--rom", AROS_MAIN, "--ext-rom", AROS_EXT];
        args.extend(["--max-frames", frames]);
        args.extend(extra);
        let out = run(&args).unwrap().1;
        assert!(out.contains("cpu-core vp:"), "{out}");
        out.lines()
            .filter(|line| line.starts_with("GUEST"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let fixed = guest_lines("100", &["--cpu-speed", "fixed"]);
    assert!(fixed
        .iter()
        .any(|line| line.contains("DF0 failed to recalibrate")));
    let mut default = guest_lines("400", &[]);
    default.truncate(fixed.len());
    assert_eq!(default, fixed);
}

/// The same over the AROS ROM pair, which is in the repository, so this runs
/// in CI. AROS changes a library jump and calls it before it has turned the
/// instruction cache on, which `vp` once got wrong.
#[test]
fn vp_core_replays_an_m68k_rs_aros_boot() {
    let log = std::env::temp_dir().join(format!("vp-aros-{}.log", std::process::id()));
    let log_arg = log.to_str().unwrap();
    let run_with = |extra: &[&str]| {
        let mut args = vec!["--rom", AROS_MAIN, "--ext-rom", AROS_EXT];
        args.extend(["--cpu-speed", "fixed", "--max-instructions", "0"]);
        args.extend(["--max-frames", "200"]);
        args.extend(extra);
        run(&args).unwrap().1
    };
    let recorded = run_with(&["--cpu-core", "m68k-rs", "--record", log_arg]);
    assert!(recorded.contains("DF0 failed to recalibrate"), "{recorded}");
    for jit in WITH_AND_WITHOUT_JIT {
        let out = run_with(&["--cpu-core", "vp", "--replay", log_arg, "--jit", jit]);
        assert!(
            out.contains("REPLAY CLEAN") && out.contains("zero divergences"),
            "vp diverged from m68k-rs, --jit {jit}:\n{out}"
        );
        assert!(out.contains("cpu-core vp:"), "{out}");
        assert_mostly_native(jit, &out);
    }
    let _ = std::fs::remove_file(&log);
}

/// Seeded divergence (a): perturbing one logged `IoRead` value. Detection
/// is indirect (see `Log::perturb_io_read_value`'s own doc comment): the
/// player itself never validates a read's *value*, only that it serves
/// whatever the log says, so the corruption is only caught once it has
/// visibly changed guest control flow -- here, a few dozen instructions
/// later, when a *different* I/O access than the corrupted one's own next
/// occurrence turns up at an unexpected ordinal. `n = 10` (the 11th
/// logged `IoRead`) was chosen empirically: this boot's very first
/// `IoRead`s are the CPU's own RESET-vector SSP/PC fetches, which real
/// Kickstart boot code discards within its first few instructions (it
/// programs its own supervisor stack immediately) -- corrupting index 0
/// was tried and, as expected once understood, produced no observable
/// effect at all. Index 10 lands inside early polling activity and is
/// reliably observed to diverge.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn seeded_divergence_a_perturbed_io_read_value() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let (log_path, _record_stdout) = replay_gate::record(&rom, &hd, 60, "seed-a", None);

    let (ok_clean, clean_out) = replay_gate::replay(&rom, &hd, &log_path);
    assert!(ok_clean, "uncorrupted log must replay clean:\n{clean_out}");
    assert!(clean_out.contains("REPLAY CLEAN"));

    let corrupted = replay_gate::Log::read(&log_path).perturb_io_read_value(10);
    let corrupted_path = std::env::temp_dir().join(format!(
        "machine-hosted-replay-seed-a-corrupted-{}.log",
        std::process::id()
    ));
    corrupted.write(&corrupted_path);

    let (ok_bad, bad_out) = replay_gate::replay(&rom, &hd, &corrupted_path);
    eprintln!("{bad_out}");
    assert!(!ok_bad, "corrupted log must not replay as a success");
    assert!(
        bad_out.contains("WEDGED") && bad_out.contains("replay divergence"),
        "expected a reported replay divergence:\n{bad_out}"
    );
    assert!(
        !bad_out.contains("REPLAY CLEAN"),
        "a corrupted log must never report clean:\n{bad_out}"
    );
}

/// Seeded divergence (b): dropping the first `IplChange` event. Detected
/// as a log desync -- the player's next attempted I/O access finds a
/// different event kind at the head of the queue (whatever followed the
/// dropped `IplChange`), reported immediately rather than silently
/// consuming the wrong event.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn seeded_divergence_b_dropped_ipl_change() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let (log_path, _record_stdout) = replay_gate::record(&rom, &hd, 60, "seed-b", None);

    let (ok_clean, clean_out) = replay_gate::replay(&rom, &hd, &log_path);
    assert!(ok_clean, "uncorrupted log must replay clean:\n{clean_out}");

    let corrupted = replay_gate::Log::read(&log_path).drop_ipl_change(0);
    let corrupted_path = std::env::temp_dir().join(format!(
        "machine-hosted-replay-seed-b-corrupted-{}.log",
        std::process::id()
    ));
    corrupted.write(&corrupted_path);

    let (ok_bad, bad_out) = replay_gate::replay(&rom, &hd, &corrupted_path);
    eprintln!("{bad_out}");
    assert!(!ok_bad, "corrupted log must not replay as a success");
    assert!(
        bad_out.contains("WEDGED") && bad_out.contains("replay divergence"),
        "expected a reported replay divergence:\n{bad_out}"
    );
}

/// Seeded divergence (c): flipping one byte inside a `DeviceWrite`
/// event's data payload. Targets index 600 of 627 device-writes in this
/// 60-frame recording -- in this boot configuration, a hostblk/pktport
/// DMA span into fast RAM (512-byte sector-sized spans, unlike the
/// blitter's own small chip-RAM row writes) -- rather than an early one:
/// the corrupted byte needs to be read back by the guest before it can
/// change control flow, and DMA'd sector data is read back almost
/// immediately (filesystem/RDB parsing).
///
/// **What this actually detects, confirmed rather than assumed:** a mid-
/// run log desync (`replay log desync: expected an I/O event ...`), well
/// before the log's `End` record is ever reached -- the corrupted byte
/// changes guest behaviour quickly enough that this is caught the
/// ordinary way, the same mechanism cases (a)/(b)/(d) use. The `Event::
/// End` whole-RAM digest added after this test was written (see
/// `seeded_divergence_e_*`'s own doc comment) is a backstop for
/// divergences that *survive undetected* until the end of the log; it is
/// not what fires here, since the mid-run desync is reached first and a
/// `Player`'s divergence is sticky (only the *first* one is ever kept,
/// `Player::record_divergence`'s own doc comment) -- this run's own
/// output is exactly the desync line, never `RAM digest mismatch at
/// End`. An early chip-RAM (blitter) span, by contrast, does *not* cause
/// a mid-run desync in this boot configuration -- see
/// `seeded_divergence_e_*` for that case, which relies entirely on the
/// End-digest backstop instead.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn seeded_divergence_c_flipped_device_write_byte() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let (log_path, _record_stdout) = replay_gate::record(&rom, &hd, 60, "seed-c", None);

    let (ok_clean, clean_out) = replay_gate::replay(&rom, &hd, &log_path);
    assert!(ok_clean, "uncorrupted log must replay clean:\n{clean_out}");

    // Index 600 (of 627 in this 60-frame recording) is a hostblk DMA span
    // into fast RAM, read back by the guest almost immediately (sector
    // data feeding filesystem/RDB parsing) -- chosen empirically the same
    // way case (a)'s `IoRead` index was: an early index landed on data
    // never revisited within this short recording and was not detected.
    let corrupted = replay_gate::Log::read(&log_path).flip_device_write_byte(600);
    let corrupted_path = std::env::temp_dir().join(format!(
        "machine-hosted-replay-seed-c-corrupted-{}.log",
        std::process::id()
    ));
    corrupted.write(&corrupted_path);

    let (ok_bad, bad_out) = replay_gate::replay(&rom, &hd, &corrupted_path);
    eprintln!("{bad_out}");
    assert!(!ok_bad, "corrupted log must not replay as a success");
    assert!(
        bad_out.contains("WEDGED") && bad_out.contains("replay divergence"),
        "expected a reported replay divergence:\n{bad_out}"
    );
}

/// Seeded divergence (d): dropping the first `ClassificationTransition`
/// event. Expected detection point, per the milestone brief: "the Io-read
/// address assert fires at the first access the stale table misclassifies".
/// Confirmed: with the first transition (the overlay-clear retype) missing,
/// the player keeps treating low chip RAM as `Io` past the point the real
/// table switched it to `Ram`, so the very next access there is looked up
/// against the log as an `IoRead`/`IoWrite` instead of served from
/// `GuestMemory` -- observed here as an `IoWrite` mismatch (the address
/// the player expected from the stale-Io path does not match what the log
/// says came next, since the recorder itself stopped logging that address
/// once its own table flipped to `Ram`).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn seeded_divergence_d_dropped_classification_transition() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let (log_path, _record_stdout) = replay_gate::record(&rom, &hd, 60, "seed-d", None);

    let (ok_clean, clean_out) = replay_gate::replay(&rom, &hd, &log_path);
    assert!(ok_clean, "uncorrupted log must replay clean:\n{clean_out}");

    let corrupted = replay_gate::Log::read(&log_path).drop_classification_transition(0);
    let corrupted_path = std::env::temp_dir().join(format!(
        "machine-hosted-replay-seed-d-corrupted-{}.log",
        std::process::id()
    ));
    corrupted.write(&corrupted_path);

    let (ok_bad, bad_out) = replay_gate::replay(&rom, &hd, &corrupted_path);
    eprintln!("{bad_out}");
    assert!(!ok_bad, "corrupted log must not replay as a success");
    assert!(
        bad_out.contains("WEDGED") && bad_out.contains("replay divergence"),
        "expected a reported replay divergence:\n{bad_out}"
    );
}

/// Seeded divergence (e): dropping one blitter-span `DeviceWrite` event
/// (a chip-RAM-range span from the blitter's own synchronous writes, as
/// opposed to a DMA span from hostblk/pktport/pcibridge).
///
/// **History, not just the current behaviour:** the first version of this
/// test recorded that dropping an *early* chip-RAM span was never
/// observed to diverge in a headless (no `--graphics`/screenshot) boot --
/// register-only checkpoints (`docs/cpu-core-proposal.md` §5.3's own
/// design: `D0-D7, A0-A7, PC, SR`, no RAM hash) cannot see a divergence
/// confined to RAM content the guest CPU never reads back, and an early
/// span in this boot's draw sequence is itself usually overwritten by a
/// later legitimate blit before the recording ends anyway -- so even a
/// whole-RAM comparison at the very end would find nothing left to
/// disagree about. That finding was real and is kept in `docs/replay-
/// log.md`'s history, but it also named the actual gap precisely enough
/// to fix: a whole-RAM digest in the log's `End` record
/// (`Event::End::chip_ram_digest`/`fast_ram_digest`), computed by the
/// recorder from what really happened and recomputed by the player from
/// its own replayed RAM, catches exactly this class -- *provided* the
/// corrupted bytes are still different at the moment the log ends, which
/// is why this test targets the **last** chip-RAM `DeviceWrite`
/// (`Log::drop_nth_chip_ram_device_write_from_end(0)`) rather than an
/// early one: the last span in the recording has no later blit left to
/// paper over it.
///
/// **The caveat this does not remove:** detection is at End, not at the
/// dropped event's own ordinal -- a digest mismatch says "the final RAM
/// states disagree somewhere," not where. Localizing a RAM-only
/// divergence to the instruction that caused it needs C2's checkpointed-
/// RAM-snapshot bisection, deferred (`docs/cpu-core-proposal.md` §5.3's
/// own risk section: "a ring with checkpointed RAM snapshots when a
/// divergence window is known").
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and HD image on disk; run with --ignored"]
fn seeded_divergence_e_dropped_blitter_span_detected_via_ram_digest_at_end() {
    let rom = kickstart_a1200();
    let hd = hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let (log_path, _record_stdout) = replay_gate::record(&rom, &hd, 60, "seed-e", None);

    let (ok_clean, clean_out) = replay_gate::replay(&rom, &hd, &log_path);
    assert!(ok_clean, "uncorrupted log must replay clean:\n{clean_out}");
    assert!(clean_out.contains("REPLAY CLEAN"));

    let corrupted = replay_gate::Log::read(&log_path).drop_nth_chip_ram_device_write_from_end(0);
    let corrupted_path = std::env::temp_dir().join(format!(
        "machine-hosted-replay-seed-e-corrupted-{}.log",
        std::process::id()
    ));
    corrupted.write(&corrupted_path);

    let (ok_bad, bad_out) = replay_gate::replay(&rom, &hd, &corrupted_path);
    eprintln!("{bad_out}");
    assert!(!ok_bad, "corrupted log must not replay as a success");
    assert!(
        bad_out.contains("WEDGED") && bad_out.contains("RAM digest mismatch at End"),
        "expected a reported RAM-digest divergence at End:\n{bad_out}"
    );
    assert!(
        bad_out.contains("chip RAM"),
        "expected the mismatch to name chip RAM specifically:\n{bad_out}"
    );
}

// ---- devicetree.resource (docs/devicetree-resource.md, issue #19) --------

/// Boot with the given dtboard arguments and return the serial log. Every
/// DTProbe/loader line is asserted against by the callers; nothing here
/// reads the absence of a complaint as success.
fn run_dtprobe(label: &str, extra: &[&str], hd: &str) -> String {
    let rom = kickstart_a1200();
    let log = std::env::temp_dir().join(format!(
        "machine-hosted-dtprobe-{}-{label}.serial.log",
        std::process::id()
    ));
    let mut args = vec![
        "--cpu-speed",
        "cycle",
        "--rom",
        &rom,
        "--hostblk",
        hd,
        "--max-frames",
        "3000",
        "--max-instructions",
        "2000000000",
        "--serial-log",
        log.to_str().unwrap(),
        "--inspect",
    ];
    args.extend_from_slice(extra);
    let (status, stdout) = run(&args).unwrap();
    eprintln!("exit: {status:?}");
    eprintln!("{stdout}");
    std::fs::read_to_string(&log).unwrap_or_else(|e| panic!("read serial log {log:?}: {e}"))
}

/// Emu68's `powerpc.library`, both halves as released (`scripts/fetch-powerpc-library.sh`), on our PowerPC:
/// `PPCProbe` calls PowerPC code, is called by it, and has both processors run at once
/// (`docs/powerpc-library-notes.md` section 5; the image is `scripts/patch-ppcprobe-hdf.sh`'s). With the MMU
/// on, as `68040.library` has it.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM, the PPCProbe HDF and Emu68's powerpc.library on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_runs_powerpc_code() {
    let rom = kickstart_a1200();
    let hd = fixture("M68K_TEST_PPCPROBE_HDF", "m68k-machine-ppcprobe.hdf");
    let library = fixture("M68K_TEST_PPC_LIBRARY", "ppc/powerpc.library");
    let ppc_rom = fixture("M68K_TEST_PPC_ROM", "ppc/ppc.rom");
    if !have_fixtures(&[&rom, &hd, &library, &ppc_rom]) {
        return;
    }
    let boot = |speed: &str, jit: &str, ppc_jit: &str, more: &[&str]| {
        let mut args = vec![
            "--rom",
            &rom,
            "--hostblk",
            &hd,
            "--fast-ram-mb",
            "128",
            "--dtboard",
            "--pcibridge=pcie",
            "--boot-module",
            &library,
            "--ppc-rom",
            &ppc_rom,
            "--cpu-speed",
            speed,
            "--jit",
            jit,
            "--ppc-jit",
            ppc_jit,
            "--max-instructions",
            "0",
            "--max-frames",
            "900",
        ];
        args.extend(more);
        let (status, stdout) = run(&args).unwrap();
        eprintln!("exit: {status:?}\n{stdout}");
        for marker in [
            "devicetree.resource: announced 65536 bytes at $FFEF0000",
            "ppc: [PPC] Boot message received",
            // Without these two most programs run all the same.
            "ppc: [PPC] Packet sent",
            "ppc: [PPC.m68k] Interrupt received",
            "PPCPROBE what went back and forth: PASS",
            "PPCPROBE it runs beside the 68k: PASS",
            "PPCPROBE result: ALL PASS",
            "PPCProbe: return code 0",
        ] {
            assert!(stdout.contains(marker), "{speed}: no {marker:?}");
        }
        assert!(!stdout.contains("ppc: Exception"), "{speed}: a crash");
        assert_eq!(
            stdout.matches("Booting Emu68-PowerPC Kernel").count(),
            1,
            "{speed}: the machine was reset"
        );
        stdout
    };
    let turns = ["--ppc-thread", "off"];
    boot("max", "off", "off", &turns);
    // A 68k this fast is done with the PowerPC's start before the PowerPC would have had a turn.
    if HAS_JIT {
        boot("max", "on", "off", &turns);
        ran_native(&boot("max", "on", "on", &turns));
    }
    // On a thread of its own, also if one is slow to hear of the other.
    for ppc_jit in if HAS_JIT {
        &["off", "on"][..]
    } else {
        &["off"]
    } {
        for more in [&[][..], &["--ppc-jitter", "1"], &["--ppc-jitter", "2"]] {
            let args = [&["--ppc-thread", "on", "--direct-map", "on"], more].concat();
            let stdout = boot("max", if HAS_JIT { "on" } else { "off" }, ppc_jit, &args);
            assert!(stdout.contains("ppc: on a thread of its own"));
            assert!(!stdout.contains("ppc: STUCK"));
            if *ppc_jit == "on" {
                ran_native(&stdout);
            }
        }
    }
    // And the same each time, when the host's clock has no say.
    let fixed = |more: &[&str]| boot("fixed", "off", "off", more);
    assert_eq!(fixed(&[]), fixed(&[]));
    // With turns of random length, which are the same for a seed.
    let (one, two) = (&["--ppc-turns", "1"], &["--ppc-turns", "2"]);
    let first = fixed(one);
    assert_eq!(first, fixed(one));
    assert_ne!(first, fixed(two));
}

/// Of a run with native code for the PowerPC: most of what the PowerPC did was native code.
fn ran_native(stdout: &str) {
    let line = |what| stdout.lines().find(|l| l.contains(what)).expect(what);
    let number = |line: &str, after| -> u64 {
        let rest = line.split_once(after).expect(after).1;
        let digits = rest.split(|c: char| !c.is_ascii_digit()).next();
        digits.unwrap().parse().expect(after)
    };
    let native = line("ppc jit: ");
    assert_eq!(number(native, " rejected: "), 0);
    let all = number(line(" interrupts from the 68k"), "ppc: ");
    let native = number(native, " instructions: ");
    assert!(native > all / 2, "{native} of {all}");
}

/// WarpOS programs that others built, with vbcc, gcc and StormC (`scripts/warpos-programs.sh`), and
/// one that is compiled, assembled and linked here by PowerPC programs. What they write is what they
/// write under volamos, which has its own `powerpc.library`: the script's `--volamos` prints this table.
///
/// Their files are on a `pktport` volume. If its handler has exec free something that is not exec's,
/// each lock costs the ten seconds of an alert, and the frames here do not suffice.
#[test]
fn kickstart_3_2_2_a1200_runs_warpos_programs() {
    #[rustfmt::skip]
    const OUTPUTS: [(&str, usize, u64); 17] = [
        ("68k.asm", 7358, 0x2770b057b4ce59ed),
        ("68k.o", 2036, 0x82b1f41d43395cfc),
        ("a.jpg", 7490, 0x4bbbf1e173d8b6c2),
        ("a.ppm", 230415, 0xb6c57c0127848d0c),
        ("b.jpg", 11176, 0xe6bce8d57139f77d),
        ("b.ppm", 230415, 0xc56ce0e87f904aa7),
        ("c.jpg", 7112, 0xee46d98c8f40d976),
        ("compiled", 32580, 0x7c6a395b1d38e4dc),
        ("gcc.bz2", 49361, 0x5b258abbca40f480),
        ("hello", 6, 0x922513e07c5a21d3),
        ("messages", 2967, 0x7be93516ada46e17),
        ("messages68k", 2155, 0xbdccb153f3ad59ff),
        ("ppc.asm", 6258, 0x219a6e4e7cb07d4e),
        ("ppc.o", 2168, 0xb22777d771115b35),
        ("results", 1849, 0xed17f1c8081eb002),
        ("text", 267641, 0x03c2ff4be053350a),
        ("vbcc.bz2", 49361, 0x5b258abbca40f480),
    ];
    let rom = kickstart_a1200();
    let hd = fixture("M68K_TEST_WARPOS_HDF", "m68k-machine-warpos.hdf");
    let programs = fixture("M68K_TEST_WARPOS_WORK_HDF", "warpos-work.hdf");
    let library = fixture("M68K_TEST_PPC_LIBRARY", "ppc/powerpc.library");
    let ppc_rom = fixture("M68K_TEST_PPC_ROM", "ppc/ppc.rom");
    if !have_fixtures(&[&rom, &hd, &programs, &library, &ppc_rom]) {
        return;
    }
    // `fixed`, so that a slow host does not run out of frames. And with a thread for the PowerPC, which has to have time enough.
    let turns = ["--cpu-speed", "fixed", "--max-frames", "8000"];
    let thread = [
        "--cpu-speed",
        "max",
        "--max-frames",
        "3000",
        // Off by default in a debug build.
        "--direct-map",
        "on",
        "--ppc-thread",
        "on",
        "--ppc-jitter",
        "1",
    ];
    let runs: &[(&str, &[&str])] = if HAS_JIT {
        &[("off", &turns), ("on", &turns), ("on", &thread)]
    } else {
        &[("off", &turns)]
    };
    for (ppc_jit, more) in runs {
        let work =
            std::env::temp_dir().join(format!("machine-hosted-warpos-{}.hdf", std::process::id()));
        std::fs::copy(&programs, &work).expect("copy the programs' volume");
        let work = work.to_str().unwrap();
        let mut args = vec![
            "--rom",
            &rom,
            "--hostblk",
            &hd,
            "--pktvol",
            work,
            "--pktvol-writable",
            "--fast-ram-mb",
            "128",
            "--dtboard",
            "--pcibridge=pcie",
            "--boot-module",
            &library,
            "--ppc-rom",
            &ppc_rom,
            "--max-instructions",
            "0",
            "--ppc-jit",
            ppc_jit,
        ];
        args.extend(*more);
        let (status, stdout) = run(&args).unwrap();
        eprintln!("exit: {status:?}\n{stdout}");
        if *ppc_jit == "on" {
            ran_native(&stdout);
        }
        assert!(stdout.contains("WARPOS done"), "not all programs ended");
        assert!(!stdout.contains("ppc: Exception"), "a crash");
        let codes = (stdout.lines()).filter(|l| l.contains("WARPOS ") && l.contains("return code"));
        let (own, others): (Vec<_>, Vec<_>) = codes.partition(|l| l.contains("out/compiled"));
        assert!(own.len() == 1 && own[0].ends_with("return code 7"));
        assert_eq!(others.len(), 15);
        assert!(others.iter().all(|l| l.ends_with("return code 0")));
        for (name, bytes, sum) in OUTPUTS {
            let data = xdftool_read_bytes(work, &format!("out/{name}"));
            let fnv = data.iter().fold(0xcbf2_9ce4_8422_2325_u64, |sum, &byte| {
                (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
            });
            assert_eq!((data.len(), fnv), (bytes, sum), "{name}");
        }
        std::fs::remove_file(work).unwrap();
    }
}

/// WarpOS programs that draw (`scripts/warpos-graphics.sh`): PPCjpeg in a window on Workbench, through
/// Picasso96's `cybergraphics.library`, and the game AThrust, which writes to our graphics board's memory
/// itself. The game asks for a screen of 320 by 200 to 256, so the board has to offer one. Its title is the
/// one that its build for the 68k shows, but for one step in some colours: with `(int)(255 * pow(x, 1))`
/// the two builds' C libraries differ.
#[test]
fn kickstart_3_2_2_a1200_runs_warpos_programs_that_draw() {
    let rom = kickstart_a1200();
    let hd = fixture(
        "M68K_TEST_WARPOS_GRAPHICS_HDF",
        "m68k-machine-warpos-graphics.hdf",
    );
    let programs = fixture(
        "M68K_TEST_WARPOS_GRAPHICS_WORK_HDF",
        "warpos-graphics-work.hdf",
    );
    let library = fixture("M68K_TEST_PPC_LIBRARY", "ppc/powerpc.library");
    let ppc_rom = fixture("M68K_TEST_PPC_ROM", "ppc/ppc.rom");
    if !have_fixtures(&[&rom, &hd, &programs, &library, &ppc_rom]) {
        return;
    }
    // "Use" in rtgmaster.library's requester, with the mode that it proposes; the PowerPC's game; Q; and
    // the same for the 68k's.
    let use_mode = "SLEEP 20\nBUTTONDOWN LEFT\nSLEEP 6\nBUTTONUP LEFT\n";
    let script = std::env::temp_dir().join(format!("warpos-graphics-{}.input", std::process::id()));
    std::fs::write(
        &script,
        format!(
            "SLEEP 1100\nMOVE 316 342\n{use_mode}SLEEP 700\nKEYDOWN 0x10\nSLEEP 5\nKEYUP 0x10\n\
             SLEEP 400\nMOVE 317 342\n{use_mode}"
        ),
    )
    .unwrap();
    // Each run is the same up to its frame.
    let shot = |name: &str, frame: u32, ppc_jit: &str, more: &[&str]| {
        let path = screenshot_path(name);
        let (last, at) = ((frame + 5).to_string(), frame.to_string());
        let mut args = vec![
            "--ppc-jit",
            ppc_jit,
            "--rom",
            &rom,
            "--hostblk",
            &hd,
            "--pktvol",
            &programs,
            "--fast-ram-mb",
            "128",
            "--dtboard",
            "--pcibridge=pcie",
            "--boot-module",
            &library,
            "--ppc-rom",
            &ppc_rom,
            "--rtgboard",
            "640x480",
            "--rtgboard-format",
            "all",
            "--input-script",
            script.to_str().unwrap(),
            "--max-instructions",
            "0",
            "--max-frames",
            &last,
            "--screenshot",
            path.to_str().unwrap(),
            "--screenshot-frame",
            &at,
        ];
        args.extend(more);
        let (status, stdout) = run(&args).unwrap();
        eprintln!("exit: {status:?}\n{stdout}");
        assert!(!stdout.contains("ppc: Exception"), "a crash");
        let picture = decode_png(&path);
        let _ = std::fs::remove_file(&path);
        (picture, stdout)
    };

    let fixed = ["--cpu-speed", "fixed"];
    let ((w, h, window), _) = shot("warpos-window", 790, "off", &fixed);
    assert_eq!((w, h), (640, 480));
    // The script's picture, from the left and top edges of the window's inside.
    for (x, y) in [(5, 5), (250, 5), (128, 96), (5, 185), (250, 185)] {
        let at = ((y + 111) * 640 + x + 104) * 4;
        for (is, should) in window[at..at + 3].iter().zip([x, y, 255 - x]) {
            // JPEG, and then 5 bits of colour.
            assert!(should.abs_diff(*is as usize) <= 14, "{is} at {x},{y}");
        }
    }

    let ((w, h, ppc), _) = shot("warpos-game", 1700, "off", &fixed);
    assert_eq!((w, h), (320, 256));
    let (bright, _) = ppc.as_chunks::<4>();
    let bright = bright.iter().filter(|p| p[0] > 200).count();
    assert!(bright > 5000, "{bright} bright pixels in the title");
    let ((w, h, m68k), stdout) = shot("warpos-game-68k", 3200, "off", &fixed);
    assert!(stdout.contains("AThrust, PowerPC: return code 0"));
    assert_eq!((w, h), (320, 256));
    assert!(ppc.iter().zip(&m68k).all(|(a, b)| a.abs_diff(*b) <= 1));
    if HAS_JIT {
        let game = ppc.clone();
        // The turns of the two processors are of as many instructions either way.
        for (name, frame, picture) in [("warpos-window", 790, window), ("warpos-game", 1700, ppc)] {
            let ((_, _, native), stdout) = shot(name, frame, "on", &fixed);
            assert!(stdout.contains("ppc jit: "));
            assert!(native == picture, "{name} is not the same with native code");
        }
        // The title stands still, so it is the same at any speed. The PowerPC draws it on its own thread, into the board's memory. (The window is
        // behind the game's requester by then, in turns too.)
        let thread = [
            "--cpu-speed",
            "max",
            "--direct-map",
            "on",
            "--ppc-thread",
            "on",
        ];
        let (parallel, _) = shot("warpos-game", 1700, "on", &thread);
        assert!(parallel.2 == game, "the game is not the same with a thread");
    }
    std::fs::remove_file(script).unwrap();
}

/// `--ppc-rom` with what cannot have it: refused, and not run without.
#[test]
fn a_powerpc_is_refused_where_it_cannot_be() {
    let file = std::env::temp_dir().join(format!("machine-hosted-ppc-{}", std::process::id()));
    std::fs::write(&file, vec![0u8; 512 * 1024]).unwrap();
    let file = file.to_str().unwrap();
    for (extra, reason) in [
        (&["--cpu-core", "m68k-rs"][..], "needs --cpu-core vp"),
        (&["--cpu-speed", "cycle"][..], "needs --cpu-core vp"),
        (
            &["--ppc-thread", "on", "--cpu-speed", "fixed"],
            "--ppc-thread on needs --cpu-speed max",
        ),
        (
            &["--ppc-thread", "on", "--direct-map", "off"],
            "--ppc-thread on needs --cpu-speed max",
        ),
        (
            &["--ppc-thread", "off", "--ppc-jitter", "1"],
            "--ppc-jitter needs",
        ),
        (
            &["--cpu-speed", "fixed", "--ppc-jitter", "1"],
            "--ppc-jitter needs",
        ),
    ] {
        let mut args = vec!["--rom", file, "--dtboard", "--ppc-rom", file];
        args.extend(extra);
        let (status, stdout) = run(&args).unwrap();
        assert!(!status.success() && stdout.contains(reason), "{stdout}");
    }
    std::fs::remove_file(file).unwrap();
}

/// With no `--ppc-thread`, the two run at once where they can, and the log says which it is.
#[test]
fn the_powerpc_has_a_thread_by_default() {
    let file = std::env::temp_dir().join(format!("machine-hosted-ppcthr-{}", std::process::id()));
    std::fs::write(&file, vec![0u8; 512 * 1024]).unwrap();
    let file = file.to_str().unwrap();
    let two = std::thread::available_parallelism().unwrap().get() >= 2;
    for (extra, thread) in [
        (&["--direct-map", "on"][..], two),
        (&["--direct-map", "on", "--ppc-thread", "off"], false),
        (&["--direct-map", "on", "--cpu-speed", "fixed"], false),
        (&["--direct-map", "off"], false),
    ] {
        let mut args = vec!["--rom", file, "--dtboard", "--ppc-rom", file];
        args.extend(["--max-instructions", "0", "--max-frames", "5"]);
        args.extend(extra);
        let (_, stdout) = run(&args).unwrap();
        let said = ["ppc: in turns with the 68k", "ppc: on a thread of its own"]
            .map(|line| stdout.contains(line));
        assert_eq!(said, [!thread, thread], "{extra:?}: {stdout}");
    }
    std::fs::remove_file(file).unwrap();
}

/// With no `--ppc-jit`, the PowerPC has native code where the direct map is, at any speed, and not where it would be slower.
#[test]
fn the_powerpc_has_native_code_by_default() {
    let file = std::env::temp_dir().join(format!("machine-hosted-ppcjit-{}", std::process::id()));
    std::fs::write(&file, vec![0u8; 512 * 1024]).unwrap();
    let file = file.to_str().unwrap();
    for (extra, native) in [
        (&["--direct-map", "on"][..], HAS_JIT),
        (&["--direct-map", "on", "--cpu-speed", "fixed"], HAS_JIT),
        (&["--direct-map", "on", "--ppc-jit", "off"], false),
        (&["--direct-map", "off"], false),
        (&["--direct-map", "off", "--ppc-jit", "on"], HAS_JIT),
    ] {
        let mut args = vec!["--rom", file, "--dtboard", "--ppc-rom", file];
        args.extend(["--max-instructions", "0", "--max-frames", "5"]);
        args.extend(extra);
        let (_, stdout) = run(&args).unwrap();
        assert!(stdout.contains("ppc: beside the 68k"), "{stdout}");
        assert!(
            stdout.contains(" interrupts from the 68k"),
            "no report: {stdout}"
        );
        assert_eq!(stdout.contains("ppc jit: "), native, "{extra:?}: {stdout}");
    }
    std::fs::remove_file(file).unwrap();
}

/// The resource, read by a real Kickstart, against facts the guest learns
/// separately (exec's MaxLocMem, the fast-RAM ConfigDev, AttnFlags, the
/// bridge's raw registers). Three machines: no bridge, a bridge on the legacy
/// layout, a bridge on the host layout (non-identity DMA).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched dtprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_dtprobe_proves_devicetree_resource() {
    let rom = kickstart_a1200();
    let hd = dtprobe_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let plain_dump = std::env::temp_dir().join(format!(
        "machine-hosted-dtprobe-{}-plain.dtb",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&plain_dump);
    let plain_dump_arg = plain_dump.to_str().unwrap().to_string();
    for (label, extra, nodes, pci_markers) in [
        (
            "plain",
            vec!["--dtboard", "--dtboard-dump", plain_dump_arg.as_str()],
            8,
            vec![],
        ),
        (
            "legacy",
            vec!["--dtboard", "--pcibridge=pcie"],
            9,
            // SLICES ($08) is always set: slicing is the card's own machinery
            // (pcibridge-protocol.md §5a), not a host decision.
            vec!["DTPROBE bridge: features $88, 0 DMA region(s)"],
        ),
        (
            "host",
            vec![
                "--dtboard",
                "--pcibridge=pcie",
                "--pcibridge-layout=host",
            ],
            9,
            vec![
                "DTPROBE bridge: features $8F, 2 DMA region(s)",
                "DTPROBE /pci ranges window base == WINDOW_BASE: expected $80000000 got $80000000 PASS",
                "DTPROBE dma-ranges bus address (low): expected $10000000 got $10000000 PASS",
            ],
        ),
    ] {
        let serial = run_dtprobe(label, &extra, &hd);
        let node_line = format!("devicetree.resource: {nodes} node(s)");
        for marker in [
            "dt.rom: board ROM loader: library copied to RAM and relocated",
            "dt.rom: board ROM loader: library started",
            node_line.as_str(),
            "DTPROBE resource node type (NT_RESOURCE=8): expected $00000008 got $00000008 PASS",
            "DTPROBE chip RAM size == exec's MaxLocMem: expected $00200000 got $00200000 PASS",
            "DTPROBE the timer is found as an HPET: expected $00000001 got $00000001 PASS",
            "DTPROBE the timer goes as fast as the E clock: expected $00000001 got $00000001 PASS",
            "DTPROBE a memory node sits at the fast-RAM board's AUTOCONFIG base: expected $00000001 got $00000001 PASS",
            "DTPROBE cpu compatible matches exec's AttnFlags: expected $00000001 got $00000001 PASS",
            // The public structure layout (devicetree-resource.md §2a),
            // read by raw offset and checked against the calls.
            "DTPROBE base +38 is the root: expected $00000001 got $00000001 PASS",
            "DTPROBE node/property fields disagreeing with the calls: expected $00000000 got $00000000 PASS",
            "DTPROBE result: ALL PASS",
        ]
        .into_iter()
        .chain(pci_markers.iter().copied())
        {
            assert!(
                serial.contains(marker),
                "{label}: expected {marker:?} -- serial log:\n{serial}"
            );
        }
        assert!(
            // The serial log prefixes guest lines with "GUEST | ".
            !serial.lines().any(|l| l.contains("DTPROBE") && l.ends_with("FAIL")),
            "{label}: a DTPROBE check failed:\n{serial}"
        );
    }

    // The same tree with NOP tokens before the root and before its first
    // property. Both are legal FDT and accepted by the resource. The one
    // inside the root is what libfdt leaves when it deletes; the one before
    // the root is spec-legal but not something libfdt itself produces.
    // Every fact DTProbe checks is unchanged, so its raw structure-block
    // reads must step over them and still pass.
    let blob = std::fs::read(&plain_dump).expect("the plain run dumped its tree");
    let nopped = std::env::temp_dir().join(format!(
        "machine-hosted-dtprobe-{}-nops.dtb",
        std::process::id()
    ));
    let nops = with_nops_around_the_root(&blob);
    machine_core::fdt::Fdt::new(&nops)
        .and_then(|f| f.validate())
        .expect("the host's own reader accepts the NOP'd tree");
    std::fs::write(&nopped, &nops).unwrap();
    let _ = std::fs::remove_file(&plain_dump);
    let serial = run_dtprobe(
        "nops",
        &["--dtboard", "--dtboard-blob", nopped.to_str().unwrap()],
        &hd,
    );
    let _ = std::fs::remove_file(&nopped);
    // Positive evidence the NOP'd tree is the one that was served and
    // registered, not a generated one.
    let registered = format!(
        "devicetree.resource: 8 node(s), 16 properties, {} bytes",
        nops.len()
    );
    for marker in [
        registered.as_str(),
        "DTPROBE the structure block holds the root's BEGIN_NODE, then its name: expected $00000001 got $00000001 PASS",
        "DTPROBE base +50 is the strings block (the root's first property name offset): expected $00000001 got $00000001 PASS",
        "DTPROBE base +46 is the structure block (blocks as far apart as the served header says): expected $00000001 got $00000001 PASS",
        "DTPROBE result: ALL PASS",
    ] {
        assert!(serial.contains(marker), "nops: expected {marker:?} -- serial log:\n{serial}");
    }
    assert!(
        !serial
            .lines()
            .any(|l| l.contains("DTPROBE") && l.ends_with("FAIL")),
        "nops: a DTPROBE check failed:\n{serial}"
    );
}

/// Fast RAM that no board announces (docs/pcie-library.md §15): `devicetree.resource` adds it
/// to exec's memory, where the tree says, and DOS comes up with it. An address that a board
/// gets leaves the guest without, and working.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched dtprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_is_told_of_fast_ram_without_a_board() {
    let rom = kickstart_a1200();
    let hd = dtprobe_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    for (at, added) in [
        ("0x10000000", true),
        ("0x0bb60000", true),
        ("0x60000000", true),
        ("0x40000000", false), // where the first board goes
    ] {
        let serial = run_dtprobe(
            &format!("ram-{at}"),
            &["--dtboard", "--pcibridge=pcie", "--fast-ram-at", at],
            &hd,
        );
        let marker = format!(
            "devicetree.resource: added 268435456 bytes of memory at ${}",
            at[2..].to_uppercase()
        );
        assert_eq!(
            serial.contains(&marker),
            added,
            "{at}: {marker:?}:\n{serial}"
        );
        assert!(
            serial.contains("DTPROBE result: ALL PASS"),
            "{at}: DOS did not come up:\n{serial}"
        );
    }
}

/// The same for AROS, whose MMU knows nothing of such RAM until the resource has it mapped
/// (docs/devicetree-resource.md section 4a): without that, the first look at it is an alert.
#[test]
fn aros_68k_is_told_of_fast_ram_without_a_board() {
    for at in ["2D100000", "60000000"] {
        let (status, stdout) = run(&[
            "--rom",
            AROS_MAIN,
            "--ext-rom",
            AROS_EXT,
            "--dtboard",
            "--fast-ram-at",
            &format!("0x{at}"),
            "--max-frames",
            "500",
            "--max-instructions",
            "0",
        ])
        .unwrap();
        assert!(
            stdout.contains(&format!(
                "devicetree.resource: added 268435456 bytes of memory at ${at}"
            )),
            "{status:?}\n{stdout}"
        );
    }
}

/// The boards take the A1200's Kickstart from the CD of AmigaOS if there is no other. Of any CD: it
/// goes by names and the ROM's header.
#[test]
#[ignore = "requires a user-supplied AmigaOS CD image on disk; run with --ignored"]
fn the_amigaos_cd_has_a_kickstart_that_is_found() {
    use machine_core::iso::{find_kickstart, KICKSTART_SIZE};
    let cd = fixture("M68K_TEST_ISO", "AmigaOS3.2CD.iso");
    if !have_fixtures(&[&cd]) {
        return;
    }
    let image = std::fs::read(&cd).unwrap();
    let mut rom = vec![0; KICKSTART_SIZE];
    let read = |at: u64, buf: &mut [u8]| {
        let from = image.get(at as usize..).and_then(|i| i.get(..buf.len()));
        from.map(|from| buf.copy_from_slice(from)).is_some()
    };
    let found = find_kickstart(read, (&mut rom[..]).try_into().unwrap()).unwrap();
    eprintln!("{} {:?}", found.name(), found.rev);
    assert!(found.rev.0 >= 47, "{found:?}");
}

/// `blob` with an `FDT_NOP` before the root's `BEGIN_NODE` and another after
/// the root's (empty, one-longword) name, header fixed up to match.
fn with_nops_around_the_root(blob: &[u8]) -> Vec<u8> {
    let be = |o: usize| u32::from_be_bytes(blob[o..o + 4].try_into().unwrap()) as usize;
    let off_struct = be(8);
    assert_eq!(
        be(off_struct),
        1,
        "the structure block opens with the root's BEGIN_NODE"
    );
    let nop = 4u32.to_be_bytes();
    let mut out = blob[..off_struct].to_vec();
    out.extend_from_slice(&nop);
    out.extend_from_slice(&blob[off_struct..off_struct + 8]); // BEGIN_NODE, ""
    out.extend_from_slice(&nop);
    out.extend_from_slice(&blob[off_struct + 8..]);
    let mut put = |o: usize, v: usize| out[o..o + 4].copy_from_slice(&(v as u32).to_be_bytes());
    put(4, be(4) + 8); // totalsize
    for field in [12, 16] {
        // strings / memory reservations, if they follow the structure block
        if be(field) > off_struct {
            put(field, be(field) + 8);
        }
    }
    put(36, be(36) + 8); // size_dt_struct
    out
}

/// Without the card there is no resource, and the probe says so (the positive
/// control for every "resource present" claim above).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched dtprobe HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_without_a_dtboard_there_is_no_devicetree_resource() {
    let rom = kickstart_a1200();
    let hd = dtprobe_hd_image();
    if !have_fixtures(&[&rom, &hd]) {
        return;
    }
    let serial = run_dtprobe("absent", &[], &hd);
    assert!(
        serial.contains("DTPROBE openresource: FAIL devicetree.resource is not present"),
        "expected the probe to report the resource absent:\n{serial}"
    );
    assert!(!serial.contains("devicetree.resource: init entry"));
}

/// A tree this test builds, then breaks in one specific way.
fn dt_good_blob() -> Vec<u8> {
    use machine_core::fdt::{build_machine_tree, MachineDesc, MACHINE_TREE_MAX};
    let desc = MachineDesc {
        cpu: "68040",
        memory: [(0, 0x0020_0000), (0x5000_0000, 0x1000_0000)],
        memory_count: 2,
        unannounced: None,
        pci: None,
        timer: None,
        i8042: None,
        emu68_version: None,
    };
    let mut buf = vec![0u8; MACHINE_TREE_MAX];
    let n = build_machine_tree(&desc, &mut buf).unwrap();
    buf.truncate(n);
    buf
}

fn be32_at(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

fn set_be32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
}

/// Offset of the first FDT_PROP token in the structure block.
fn first_prop_token(b: &[u8]) -> usize {
    let mut at = be32_at(b, 8) as usize;
    while be32_at(b, at) != 3 {
        at += 4;
    }
    at
}

/// What `ListDeviceTree` prints for every property of the tree in `blob`,
/// in document order, as (key path, property name, value): its key path is
/// the node names joined by `/` from the root's `/`.
fn expected_listdt(blob: &[u8]) -> Vec<(String, String, Vec<u8>)> {
    let fdt = machine_core::fdt::Fdt::new(blob).expect("the dumped tree parses");
    let mut path: Vec<String> = Vec::new();
    let mut out = Vec::new();
    fdt.walk(|e| match e {
        machine_core::fdt::Event::Begin { name, .. } => {
            path.push(String::from_utf8_lossy(name).into_owned())
        }
        machine_core::fdt::Event::End => {
            path.pop();
        }
        machine_core::fdt::Event::Prop { name, value } => {
            let key = format!("/{}", path[1..].join("/"));
            out.push((
                key,
                String::from_utf8_lossy(name).into_owned(),
                value.to_vec(),
            ));
        }
    })
    .expect("the dumped tree walks");
    out
}

/// One `ListDeviceTree` line at LEVEL 1, checked against the property it
/// should describe: `["key"]["name"] : kind[len] = value`, where the value
/// is a quoted string (kind `chars`) or the bytes in hex. The tool prints a
/// string only up to its first NUL, so for a string list only the first
/// string and the total length can be checked from its output; the
/// DTProbe layout walk covers the value pointer itself.
fn check_listdt_line(line: &str, key: &str, name: &str, value: &[u8]) -> Result<(), String> {
    let head = format!("[\"{key}\"][\"{name}\"] : ");
    let rest = line
        .strip_prefix(&head)
        .ok_or_else(|| format!("expected a line for {key} {name}"))?;
    let (kind, rest) = rest.split_once('[').ok_or("no length")?;
    let (len, rest) = rest.split_once(']').ok_or("no length")?;
    if len.parse::<usize>().ok() != Some(value.len()) {
        return Err(format!("length {len}, tree has {}", value.len()));
    }
    let shown = rest.strip_prefix(" = ").ok_or("no value")?;
    if kind == "chars" {
        let text = shown
            .strip_prefix('"')
            .and_then(|t| t.strip_suffix('"'))
            .ok_or("chars value not quoted")?;
        let nul = value.iter().position(|&b| b == 0).unwrap_or(value.len());
        if text.as_bytes() != &value[..nul] {
            return Err(format!("text {text:?}"));
        }
    } else {
        let bytes: Vec<u8> = shown
            .split_whitespace()
            .map(|h| u8::from_str_radix(h, 16).map_err(|e| format!("hex {h:?}: {e}")))
            .collect::<Result<_, _>>()?;
        if bytes != value {
            return Err(format!("bytes {bytes:02x?}"));
        }
    }
    Ok(())
}

/// Emu68's own `ListDeviceTree`, unmodified, as the independent oracle
/// (docs/devicetree-resource.md section 7). It calls none of the resource's
/// functions: it walks the public structures (section 2a) from the base, so
/// this proves the layout a structure-walking client relies on. Every
/// property it prints is checked, in order, against the exact tree the host
/// served (`--dtboard-dump`), and it must print every property there is.
/// Two machines: no bridge, and a bridge on the host layout (whose `/pci`
/// `ranges`/`dma-ranges` are the longest values in the tree).
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the patched listdt HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_emu68_listdevicetree_walks_the_served_tree() {
    let rom = kickstart_a1200();
    let fixture_hd = listdt_hd_image();
    if !have_fixtures(&[&rom, &fixture_hd]) {
        return;
    }
    for (label, extra) in [
        ("plain", vec![]),
        ("host", vec!["--pcibridge=pcie", "--pcibridge-layout=host"]),
    ] {
        let tmp = std::env::temp_dir();
        let tag = format!("{}-{label}", std::process::id());
        // A copy: the guest writes its log onto the image.
        let hd = tmp.join(format!("machine-hosted-listdt-{tag}.hdf"));
        std::fs::copy(&fixture_hd, &hd).unwrap();
        let dump = tmp.join(format!("machine-hosted-listdt-{tag}.dtb"));
        // Never read a previous run's tree.
        let _ = std::fs::remove_file(&dump);
        let log = tmp.join(format!("machine-hosted-listdt-{tag}.serial.log"));
        let mut args = vec![
            "--cpu-speed",
            "cycle",
            "--rom",
            &rom,
            "--hostblk",
            hd.to_str().unwrap(),
            "--hostblk-writable",
            "--max-frames",
            "3000",
            "--max-instructions",
            "2000000000",
            "--serial-log",
            log.to_str().unwrap(),
            "--dtboard",
            "--dtboard-dump",
            dump.to_str().unwrap(),
        ];
        args.extend_from_slice(&extra);
        let (status, stdout) = run(&args).unwrap();
        eprintln!("{label}: exit {status:?}\n{stdout}");
        let blob = std::fs::read(&dump)
            .unwrap_or_else(|e| panic!("{label}: the host dumped no tree ({dump:?}: {e})"));
        let listed = xdftool_read_lossy(hd.to_str().unwrap(), "listdt.log");
        let lines: Vec<&str> = listed.lines().filter(|l| !l.is_empty()).collect();
        // For failure messages: a broken layout makes the tool print
        // whatever memory it wanders into, megabytes of it.
        let shown: String = listed.chars().take(4000).collect();
        let expected = expected_listdt(&blob);
        assert!(
            expected.len() >= 13,
            "{label}: the served tree is implausibly small ({} properties)",
            expected.len()
        );
        assert_eq!(
            lines.len(),
            expected.len(),
            "{label}: ListDeviceTree printed {} line(s) for {} properties:\n{shown}",
            lines.len(),
            expected.len()
        );
        for (line, (key, name, value)) in lines.iter().zip(&expected) {
            if let Err(why) = check_listdt_line(line, key, name, value) {
                panic!("{label}: {line:?} -- {why}\nlisting:\n{shown}");
            }
        }
        if label == "host" {
            assert!(
                expected
                    .iter()
                    .any(|(k, n, _)| k == "/pci" && n == "dma-ranges"),
                "host: no /pci dma-ranges in the served tree"
            );
        }
        for f in [&hd, &dump, &log] {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// The guest's C parser against hostile trees (docs/devicetree-resource.md
/// section 5): a handful of specific lies, then a sweep of single-byte
/// corruptions -- and for EVERY one the guest must reach the same verdict as
/// the host's independent Rust reader (accept what it accepts, refuse what it
/// refuses), never crash, and never register a tree it refused. Needs no
/// disk: the resource decides at cold start.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_devicetree_resource_fails_closed_on_hostile_trees() {
    use machine_core::fdt::Fdt;
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom]) {
        return;
    }
    let good = dt_good_blob();
    let tok = first_prop_token(&good);
    let struct_off = be32_at(&good, 8) as usize;
    let struct_len = be32_at(&good, 36) as usize;

    let mut cases: Vec<(String, Vec<u8>)> = vec![("good".into(), good.clone())];
    let mut with = |name: &str, f: &dyn Fn(&mut Vec<u8>)| {
        let mut b = good.clone();
        f(&mut b);
        cases.push((name.to_string(), b));
    };
    with("bad magic", &|b| set_be32(b, 0, 0));
    with("totalsize past the file", &|b| set_be32(b, 4, 0x7fff_ffff));
    with("struct offset past the file", &|b| {
        set_be32(b, 8, 0xffff_fff0)
    });
    with("struct offset misaligned", &|b| set_be32(b, 8, 59));
    with("strings length huge", &|b| set_be32(b, 32, 0xffff_ffff));
    with("struct length huge", &|b| set_be32(b, 36, 0xffff_ffff));
    with("version too old", &|b| set_be32(b, 20, 15));
    with("last_comp_version too new", &|b| set_be32(b, 24, 99));
    with("property length oversized", &|b| {
        set_be32(b, tok + 4, 0x7fff_fff0)
    });
    with("property length 0xffffffff", &|b| {
        set_be32(b, tok + 4, u32::MAX)
    });
    with("property name offset outside strings", &|b| {
        set_be32(b, tok + 8, 0x00ff_ffff)
    });
    with("unknown token", &|b| set_be32(b, tok, 0xdead_beef));
    with("FDT_END missing", &|b| {
        set_be32(b, struct_off + struct_len - 4, 4)
    });
    with("extra END_NODE", &|b| {
        set_be32(b, struct_off + struct_len - 4, 2)
    });
    with("truncated mid-structure", &|b| b.truncate(struct_off + 20));
    with("header only", &|b| b.truncate(40));
    with("strings unterminated", &|b| {
        let so = be32_at(b, 12) as usize;
        let sl = be32_at(b, 32) as usize;
        b[so..so + sl].fill(b'x');
    });
    // A sweep: one byte replaced, at positions spread over the whole blob.
    let mut state = 0x2545_f491u32;
    for _ in 0..24 {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let at = (state >> 8) as usize % good.len();
        let val = [0u8, 0xff, 0x80, 0x01, 0x7f][(state >> 3) as usize % 5];
        let mut b = good.clone();
        b[at] = val;
        cases.push((format!("byte {at} := {val:#04x}"), b));
    }

    let mut mismatches = Vec::new();
    for (i, (name, blob)) in cases.iter().enumerate() {
        let host_ok = Fdt::new(blob).and_then(|f| f.validate()).is_ok();
        let path = std::env::temp_dir().join(format!(
            "machine-hosted-dtprobe-{}-hostile-{i}.dtb",
            std::process::id()
        ));
        std::fs::write(&path, blob).unwrap();
        let log = std::env::temp_dir().join(format!(
            "machine-hosted-dtprobe-{}-hostile-{i}.serial.log",
            std::process::id()
        ));
        let (status, stdout) = run(&[
            "--cpu-speed",
            "cycle",
            "--rom",
            &rom,
            "--dtboard",
            "--dtboard-blob",
            path.to_str().unwrap(),
            "--max-frames",
            "300",
            "--max-instructions",
            "400000000",
            "--serial-log",
            log.to_str().unwrap(),
        ])
        .unwrap();
        let serial = std::fs::read_to_string(&log).unwrap_or_default();
        let started = serial.contains("dt.rom: board ROM loader: library started");
        let declined =
            serial.contains("dt.rom: board ROM loader: library declined to start; image freed");
        eprintln!(
            "[{i:2}] {name:<40} host {} guest {} (exit {status:?})",
            if host_ok { "accepts" } else { "refuses" },
            if started {
                "STARTED"
            } else if declined {
                "declined"
            } else {
                "NEITHER"
            }
        );
        let _ = stdout;
        // exactly one outcome, and no wedge or crash on the way
        if started == declined {
            mismatches.push(format!("{name}: no single loader outcome:\n{serial}"));
        } else if started != host_ok {
            mismatches.push(format!(
                "{name}: host {} but guest {}",
                if host_ok { "accepts" } else { "refuses" },
                if started { "started" } else { "declined" }
            ));
        }
        if declined {
            assert!(
                serial.contains("devicetree.resource: init:"),
                "{name}: a declined resource must say why:\n{serial}"
            );
            assert!(
                !serial.contains("devicetree.resource: ") || !serial.contains(" node(s)"),
                "{name}: a refused tree must not also be registered:\n{serial}"
            );
        }
        let _ = std::fs::remove_file(&path);
    }
    assert!(
        mismatches.is_empty(),
        "guest and host disagree on {} tree(s):\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}

/// AmigaOS takes the date from the clock board, and can set the clock. Without the board
/// Kickstart has no `battclock.resource`, and `SetClock` fails.
#[test]
#[ignore = "requires a user-supplied Kickstart ROM and the plain Workbench HDF on disk; run with --ignored"]
fn kickstart_3_2_2_a1200_takes_the_date_from_the_clock_board() {
    let rom = kickstart_a1200();
    if !have_fixtures(&[&rom, &hd_image()]) {
        return;
    }
    let boot = |label: &str, clock: &[&str]| {
        let hd =
            std::env::temp_dir().join(format!("m68k-clock-{}-{label}.hdf", std::process::id()));
        std::fs::copy(hd_image(), &hd).unwrap();
        let script = hd.with_extension("txt");
        std::fs::write(
            &script,
            "FailAt 30\nSetClock LOAD\nDate >SYS:date1\nDate 25-Dec-31 12:34:56\nSetClock SAVE\n\
             Date 01-Jan-80 00:00:00\nSetClock LOAD\nDate >SYS:date2\n",
        )
        .unwrap();
        let hd = hd.to_str().unwrap();
        let done = Command::new(find_xdftool())
            .args([hd, "delete", "S/Startup-Sequence", "+", "write"])
            .args([script.to_str().unwrap(), "S/Startup-Sequence"])
            .status()
            .expect("xdftool runs");
        assert!(done.success());
        let mut args = vec!["--rom", &rom, "--hostblk", hd, "--hostblk-writable"];
        args.extend(["--cpu-speed", "fixed", "--max-frames", "1000"]);
        args.extend(clock);
        let (status, stdout) = run(&args).unwrap();
        eprintln!("{label}: {status:?}\n{stdout}");
        let dates = ["date1", "date2"].map(|name| xdftool_read(hd, name));
        std::fs::remove_file(hd).unwrap();
        std::fs::remove_file(&script).unwrap();
        dates
    };
    let [read, set] = boot("with", &["--clock=1545862029"]);
    assert!(read.contains("26-Dec-26 22:07:"), "the host's: {read}");
    assert!(set.contains("25-Dec-31 12:34:5"), "the guest's: {set}");
    let [read, set] = boot("without", &[]);
    assert!(read.contains("01-Jan-78 00:00:"), "none: {read}");
    assert!(set.contains("01-Jan-80 00:00:"), "none: {set}");
}
