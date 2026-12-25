/* boot_modules.h -- where the host puts 68k drivers on the pcibridge board
 * (docs/boot-modules.md; crates/machine-core/src/bootmod.rs has the same numbers). */
#ifndef BOOT_MODULES_H
#define BOOT_MODULES_H

#define BOOTMOD_STORE       0x100000UL   /* from the board's address */
#define BOOTMOD_STORE_BYTES 0x300000UL
#define BOOTMOD_MAGIC       0x424D4F44UL /* "BMOD", then a count, then the entries */
#define BOOTMOD_MAX         16
#define BOOTMOD_NAME        32           /* with the 0 at the end */
#define BOOTMOD_MAX_IMAGE   0x1000000UL  /* loaded; a limit for damaged files */

struct BootModEntry {
    ULONG offset; /* from the store's start */
    ULONG size;
    char  name[BOOTMOD_NAME];
};

#endif
