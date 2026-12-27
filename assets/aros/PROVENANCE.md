# Vendored AROS 68k ROM pair

`aros-amiga-m68k-rom.bin` and `aros-amiga-m68k-ext.bin` are the AROS
Research Operating System's m68k ROM pair, vendored into this repository
so `.github/workflows/ci.yml`'s `aros-smoke` job can boot the Phase 1 gate
("AROS smoke test enters CI here", `docs/combined-roadmap.md`) on every
commit with no network access and no dependency on an upstream mirror
staying reachable. `docs/ci.md` explains why this repo vendors rather than
fetches; this file exists so anyone auditing these two binaries can
establish exactly what they are and that shipping them is licensed,
without asking the people who put them here.

## What these files are

| File                          | Size      | Maps at  | Role                          |
|--------------------------------|-----------|----------|-------------------------------|
| `aros-amiga-m68k-rom.bin`     | 524288 B  | `$F80000` | Kickstart-replacement ROM     |
| `aros-amiga-m68k-ext.bin`     | 524288 B  | `$E00000` | Extended ROM                  |

ROM revisions, as reported by `machine-hosted`'s own ROM-identify
diagnostic on boot (which reads each image's embedded ROMTag/version
data): main ROM revision **46.12**, ext ROM revision **46.11** — see
"Local verification" below for the exact diagnostic lines.

## Upstream artifact

Both files are extracted, unmodified, from the **official AROS nightly
build** dated **2026-12-26** (SourceForge's `nightly2` tree names builds
by date, `20261226`):

- Download: `https://sourceforge.net/projects/aros/files/nightly2/20261226/Binaries/AROS-20261226-amiga-m68k-boot-iso.zip`
- That zip contains `AROS-20261226-amiga-m68k-boot-iso/aros-amiga-m68k.iso`
  (ISO9660, 466681856 bytes).
- Inside that ISO: `boot/amiga/aros-rom.bin` and `boot/amiga/aros-ext.bin`
  (renamed here to the WinUAE/FS-UAE `aros-amiga-m68k-{rom,ext}.bin`
  convention that `crates/machine-hosted` and Copperline both use).

This is the **vanilla official nightly build** — not a custom fork or
patch set. (For contrast: `~/src/external/Copperline/assets/aros/`, a
sibling project, vendors a differently-built pair from a development
branch with extra CD32/serial patches for its own emulation-fidelity
goals; this repo deliberately does not use that pair, since Phase 1 only
needs a stock, citable AROS build, and the vanilla nightly was confirmed
locally to produce identical boot behaviour for this repo's purposes —
see "Local verification" below.)

**Why this one:** the pair of 2026-09-04 crashed now and then while starting from a USB stick. AROS's library
loader kept the current directory of a caller who had already freed it, and sent packets to whatever was there
(AROS commit `a5e2ee7e53`, 2026-11-04, fixes it). Every boot did so, as its `BAD handler port` messages showed; few crashed.

## Checksums

SHA256 of the two files exactly as committed here:

```
70fc0eee4f06b252834f9a9523368599bf7690cda333c86d8a8dd0a33e531c8b  aros-amiga-m68k-rom.bin
3145c0834aa6fa39f1c53e3af4a06d8ddbe7d373fcc4cf88a280a9b2d46a18fd  aros-amiga-m68k-ext.bin
```

SHA256 of the upstream zip these were extracted from (for re-deriving the
chain from scratch; the zip itself is not vendored, only its two ROM
files):

```
75054859bb93ca46ca30d9b726c73be901ca4bf851846b51db87d0755dec02f0  AROS-20261226-amiga-m68k-boot-iso.zip
```

## Licence and source-availability notice

AROS is distributed under the **AROS Public License, version 1.1** (APL,
an MPL-derived licence) — full text in `LICENSE` in this directory, also
published at <https://aros.sourceforge.io/license.html>. The APL permits
distributing Covered Code in Executable form (§3.6, "Distribution of
Executable Versions") provided each such distribution is accompanied by a
notice that the Source Code version is available under the licence and a
description of how to obtain it. This file is that notice:

> The Source Code for `aros-amiga-m68k-rom.bin` and
> `aros-amiga-m68k-ext.bin` is available under the AROS Public License
> 1.1 from the AROS project's own repository,
> <https://github.com/aros-development-team/AROS>, and from the AROS
> nightly build system at <https://aros.sourceforge.io/>. The exact
> nightly these binaries were built from is identified above (build date
> `20261226`); AROS nightlies are built directly and reproducibly from
> that repository's `master` branch, so that repository's history is the
> Source Code corresponding to this Executable form.

No modification was made to either file after extraction from the
upstream ISO — this repository is a redistributor of the Executable form
only, not a Contributor under the APL, so no additional Modification
notice applies.

## Local verification

Before vendoring, both files were run through `machine-hosted --release`
bounded at `--max-frames 300` and confirmed to produce the Phase 1 exit
evidence on serial (`docs/ci.md`'s `aros-smoke` section has the full
rationale for the specific markers asserted in CI):

```
host  | main ROM: Kickstart rev 46.12, exec 46.12, 524288 bytes, checksum ok, boot_pc 0x00f800d8, doubled no
host  | ext ROM: Kickstart rev 46.11, exec 46.11, 524288 bytes, checksum ok, boot_pc 0x00f80002, doubled no
host  | PHASE1 HOSTED: reached overlay-cleared (frame 4, instr 564344, PC 0x00f8016c)
GUEST | ROMInfo: 1MiB ROM detected
GUEST | DF0 failed to recalibrate!?
host  | PHASE1 HOSTED: LIMIT REACHED (max-frames) -- 10015818 instructions, 300 frames, overlay cleared, final PC 0x00fe520e
```

## Refreshing this pair

Do not overwrite these files casually. When a deliberate update is
wanted (e.g. picking up upstream AROS fixes), use
`scripts/fetch-aros-rom.sh` — no longer part of CI, but kept exactly for
this: it downloads a nightly by date, verifies it end-to-end against
pinned checksums, and extracts the same two files by the same path used
here, so the refresh is mechanical and reviewable rather than ad hoc. See
that script's header and `docs/ci.md` for the full procedure. Update the
date, both file checksums, the zip checksum, and the ROM revisions in
this file together with the new binaries, in the same commit.
