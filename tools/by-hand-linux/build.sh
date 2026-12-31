# Runs in an alpine container: a small x86-64 Linux with the tools of docs/install-by-hand.md, and GRUB, into /w.
set -e
R=/tmp/r
KEYS="--keys-dir /usr/share/apk/keys/x86_64"
apk add -q alpine-keys grub mtools cpio
mkdir -p $R/etc/apk; cp /etc/apk/repositories $R/etc/apk/
apk --arch x86_64 $KEYS --root $R --initdb --no-scripts add -q busybox musl sgdisk sfdisk wipefs lsblk dosfstools efibootmgr e2fsprogs coreutils kmod partx blkid
mkdir /tmp/g /tmp/k
apk --arch x86_64 $KEYS --root /tmp/g --initdb --no-scripts --repositories-file /etc/apk/repositories add -q grub-efi linux-lts linux-firmware-none
ls /tmp/g/boot /tmp/g/usr/lib/grub
V=$(ls /tmp/g/lib/modules)
mkdir -p $R/lib/modules/$V
cd /tmp/g/lib/modules/$V
apk add -q kmod
depmod -b /tmp/g $V
for m in nvme ahci xhci_pci usb_storage uas sd_mod virtio_pci virtio_blk vfat nls_cp437 nls_iso8859_1 nls_utf8 ext4 efivarfs; do
  modprobe -d /tmp/g -S $V --show-depends $m
done | sed -n 's/^insmod \([^ ]*\).*/\1/p' | sort -u | while read -r f; do
  mkdir -p "$R/$(dirname "${f#/tmp/g/}")"; cp "$f" "$R/${f#/tmp/g/}"
done
cp modules.order modules.builtin modules.builtin.modinfo $R/lib/modules/$V/
depmod -b $R $V
cp /src/init $R/init; chmod +x $R/init
mkdir -p $R/proc $R/sys $R/dev $R/tmp $R/mnt
cd $R; find . | cpio -o -H newc 2>/dev/null | gzip -1 > /w/initrd
cp /tmp/g/boot/vmlinuz-lts /w/vmlinuz
grub-mkimage -d /tmp/g/usr/lib/grub/x86_64-efi -O x86_64-efi -o /w/grubx64.efi -p '/grub' part_gpt part_msdos fat normal linux search search_label search_fs_file configfile echo serial terminal test
mkdir -p /w/grubmods; cp /tmp/g/usr/lib/grub/x86_64-efi/*.lst /tmp/g/usr/lib/grub/x86_64-efi/*.mod /w/grubmods/
