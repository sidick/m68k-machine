m68k-machine -- try-it VM image
================================

A chipset-less Amiga that boots straight into AROS's Wanderer desktop, as a
QEMU/KVM virtual machine on an x86-64 or ARM64 host. No Linux inside: the
disk's EFI System Partition holds the machine itself (a UEFI application),
and the second partition holds the AROS system disk the 68k guest boots.

Run it
------
x86-64 host:   ./run-x86_64.sh        (needs qemu-system-x86_64 + OVMF)
ARM64 host:    ./run-aarch64.sh       (needs qemu-system-aarch64 + EDK2;
                                       uses KVM on Linux, HVF on macOS)

The pointer is a virtio tablet, so it follows the host mouse without
grabbing. The keyboard is a virtio keyboard; F11 is the Amiga Help key and
the Windows/Super keys are the Amiga keys.

Bring your own Kickstart and AmigaOS
------------------------------------
Kickstart and AmigaOS are licensed (Cloanto, Hyperion) and are not on this
image. To use your own:

* Kickstart: put the ROM file in a folder named "dropin" next to the run
  script, named KICKSTART.ROM (512 KiB; byte-swapped and doubled images are
  handled). The run scripts attach that folder as a small virtual FAT disk;
  the machine looks for \KICKSTART.ROM there and boots it instead of AROS.
* AmigaOS disk: AMIGA_HDF=/path/to/your.hdf ./run-x86_64.sh
  The image must be a whole-disk Amiga RDB image (as made by WinUAE,
  FS-UAE, amitools' rdbtool, or amibake). A whole disk always wins over the
  built-in AROS partition, so nothing else needs changing.
* No window, display over VNC instead: VNC=:1 ./run-x86_64.sh, then connect
  a VNC viewer to localhost:5901 (scripts can drive it the same way). The
  server has a password, made fresh each run and printed when the script
  starts, with a ready-made command for macOS Screen Sharing:
      open 'vnc://:PASSWORD@localhost:5901'
  VNC_PASSWORD=yours (up to 8 bytes) picks your own; VNC_PASSWORD=
  (empty) turns it off, which macOS Screen Sharing won't connect to.

What it is not (yet)
--------------------
* The display is the classic chipset (OCS/ECS-style planar), rendered at
  low resolution; there is no RTG screen in this image yet.
* No sound, no network, no floppy with AROS as it comes. With your own Kickstart
  the Amiga can drive PCI devices that you add to the VM (DRIVERS.ROM and M68K.CFG,
  docs/boot-modules.md in the source).
* AROS's Wanderer (seen in the nightly of 2026-09-30) overflows its default 8 KiB stack
  when opening drawers (an AROS issue, reproduced on other emulators); this
  image's S:Startup-Sequence raises it with `Stack 65536`. If you replace
  the Startup-Sequence, keep that line.
* Settings: M68K.CFG on the EFI partition (interactive mode, writable disk;
  `pci = prometheus` shows PCI cards to LIBS:prometheus.library, not pcie.library).

Source, licences
----------------
The machine: https://github.com/sidick/m68k-machine (MIT OR Apache-2.0).
See LICENSES/NOTICE.TXT for AROS (APL 1.1) and the other components'
licences and source.
