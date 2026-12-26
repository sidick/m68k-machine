# The hosted runner's virtio disk

**Status:** built 2026-12-25. `VirtioBlk` (`crates/machine-core/src/pci/virtio_blk.rs`) is a
virtio-blk function for the virtual PCI bus. It is what QEMU's `virtio-blk-pci` is on the UEFI
board, so 68k drivers for virtio disks can be run and tested without QEMU.

**It is a test device, and an option.** `hostblk` stays the default disk: it is faster, and needs
no PCI bridge. The UEFI board does not use this; there the disks are QEMU's or the PC's own.

## 1. Using it

```sh
machine-hosted --rom KICKSTART --pcibridge=pcie \
    --boot-module nondistribution/emu68/virtioblk.device \
    --virtio-disk boot.hdf --virtio-disk other.img --virtio-disk-writable
```

- `--virtio-disk` can be there up to 30 times. The disks are PCI devices from `00:02.0` on, so the
  driver's units are in this order. All are read-only without `--virtio-disk-writable`.
- The driver is AmigaPorts' `virtioblk.device` (`scripts/build-amigaports-drivers.sh`,
  `docs/boot-modules.md`). From the board's ROM it can boot from the disk.
- `--pcibridge-msix` gives the disks MSI-X. Without it they interrupt by INTx.

## 2. The function

From the virtio 1.x specification, sections 4.1 and 5.2. Vendor `1af4`, device `1042`, revision 1,
class `010000`. BAR0 is laid out as in `docs/virtionet.md` section 2, and BAR1 has the MSI-X
table. The code for that, for the common registers and for the queues is shared with the
network function (`pci/virtio.rs`).

| | |
|---|---|
| Features | `VERSION_1`, `BLK_SIZE` (512), `FLUSH`, and `RO` for a read-only disk |
| Queues | one, of up to 256 |
| Configuration | `capacity` at 0, `blk_size` at 20; the rest reads 0 |
| Requests | `IN`, `OUT`, `FLUSH`, `GET_ID` (`m68k-machine disk`); others are `UNSUPP` |

- Header, data and status can be cut into descriptors in any way (section 2.7.4).
- `FLUSH` has nothing to do: a write is with the host's file system before its request ends. That
  is no promise about a power cut, as with `hostblk`.
- The queue is looked at once for each raster line, and all that is in it is done then.

**Stricter than the network function.** It does nothing without a write to the doorbell (16 or 32
bits, the queue's number, at the queue's place), nor while the PCI function is no bus master, nor
before `DRIVER_OK`. Real devices are like that, and a driver that forgets one should fail here too.
The network function works without a doorbell and without bus mastering (`docs/virtionet.md`
section 2).

**Hostile input.** A request for sectors that are not there, of a length that is no number of
sectors, or a write to a read-only disk ends with `IOERR`. A chain that is no request sets
`DEVICE_NEEDS_RESET` with a configuration change interrupt (section 2.1.2), and nothing more
happens until the driver resets the device: no whole header,
no status byte, writable before readable, a loop, an indirect descriptor, an address outside RAM,
or more buffers than the queue holds. The whole chain is checked before any of it is used, and a
read that goes over its own descriptors ends.

## 3. Evidence

- Unit tests in `virtio_blk.rs`: data cut up in several ways, a bad sector, each hostile case above,
  the doorbell and bus mastering, INTx and MSI-X.
- `kickstart_3_2_2_a1200_boots_from_a_virtio_disk` (hosted, real ROM): Kickstart boots from the disk
  with no other disk there, and a file that the Amiga writes is in the image. By INTx, and by MSI-X
  with the host layout, where RAM has another address on the bus. A read-only image stays as it was.
- By hand, 2026-12-25: `BlockTest` of the driver's repository, and devsoak with SCSI tests and no
  quirks for a minute, on a second disk: no failures and no warnings.

## 4. Not there

- Disks with sectors of 4096 bytes. `BlockDevice` knows only 512. QEMU has such disks.
- A disk that is slow, or stops answering. QEMU can do that with `throttling.bps-total`.
- Discard, write zeroes, a change of size, more than one queue, indirect descriptors.
- A way to see its state with `--inspect`.
