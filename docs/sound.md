# Sound

**Status:** tried 2026-12-26. AHI plays through AmigaPorts' `intelhd.audio` on the UEFI board in
QEMU, on x86 and ARM, over this project's `pcie.library`. **The driver needs two small fixes for
that**, in section 3; they are not in its repository yet. Nothing has played on a real PC here.

This project has no sound device of its own, and this is no plan for one: PCs have the hardware,
and the driver is an ordinary AHI driver.

## 1. The drivers

| | |
|---|---|
| `intelhd.audio` 4.1 (`589dc59`, MPL-2.0) | Intel's HDA controllers: any PCI function of vendor `8086` and class `0403`. Speakers and headphones, 48 kHz, 16-bit stereo, playback only |
| `hdaudio.audio` (`5c142d9`, MPL-2.0) | the HDMI output of a GeForce GTX 960, and nothing else. Not tried: QEMU has no such card |

`intelhd.audio` was developed on an Intel `8086:9d71`. It uses codec pins that say they are a speaker or
a headphone. It leaves a line output alone, so of QEMU's codecs only `hda-micro` will do, and a
desktop PC with nothing but a line output will probably stay silent.

## 2. Running it

- AHI 4.18, from [Aminet](https://aminet.net/package/driver/audio/ahiusr_4.18). `User/Devs/ahi.device`
  goes to `nondistribution/ahi/`.
- `scripts/build-amigaports-drivers.sh intelhd.audio` builds the driver, its mode file `INTELHD`, and its
  test programs, without the fixes of section 3. With them, from a clone that has them on a
  branch: `FROM=DIRECTORY_OF_THE_CLONE scripts/build-amigaports-drivers.sh intelhd.audio@BRANCH`. The
  directory is the one that the clone, `intelhd.audio`, is in.
- On the Amiga: `DEVS:ahi.device`, `DEVS:AHI/intelhd.audio`, `DEVS:AudioModes/INTELHD`. `ENV:` must be there
  before AHI is opened, or a requester waits for it.
- QEMU: `-audiodev coreaudio,id=snd -device ich9-intel-hda -device hda-micro,audiodev=snd`
  (`coreaudio` is the Mac's; `wav,path=FILE` records).

`scripts/test-q35-sound.sh` does it all. The driver's `IntelHdTone` plays 500 Hz on the left and 750 Hz
on the right, QEMU records it, and `tools/check_tone.py` measures the recording: the pitch and the
length of each side, and every half wave. Old blocks that are played again always show, however many
in a row (tried with up to 7). Blocks that are left out show too, but not three or six of them:
the tone is the same after three blocks.

## 3. What is wrong in the driver

1. **It finds no route on QEMU.** It asks for an interrupt after each codec response (`RINTCNT` = 1), and
   never clears that status (`RIRBSTS`), as it polls. QEMU sends no more responses until it is
   cleared, so the second command times out. The chip it was developed on goes on regardless.
   Fix: clear it with each response.
2. **It plays old samples when it is late.** The buffer has four blocks of 5.3 ms, and for each wake-up
   the driver fills the one that has just played. When two have played by then, the older one is
   never filled, and is heard again. Fix: fill all that have played.

| Seconds of tone, breaks in it | as it is | with 1 | with 1 and 2 |
|---|---|---|---|
| x86, emulated on a Mac, MSI | no sound | 10 s: 310 | 10 s: 0 |
| ARM, native, INTx | no sound | 20 s: 1 | 20 s: 0 |

With both, ICH6 (`CARD=intel-hda`) and ICH9 pass, and three more runs of 5 s on ARM.

## 4. Not tried

Headphones, volume, AHI's preferences program and other AHI software, a change of display or a
warm reset while it plays, recording (the driver has none), a real PC.
