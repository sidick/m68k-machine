#!/usr/bin/env python3
"""Makes crates/ppc-vp/tests/system/exceptions.bin and exceptions.log.

The first is exceptions.s, assembled; the second is the log it writes on QEMU's
750, which `cargo test -p ppc-vp --test system` compares with ours. Both are
committed, so the test needs neither of the two programs that this does:
`qemu-system-ppc` (run as a program, nothing of it is used here) and a clang with
PowerPC, such as Homebrew's.

    tools/ppc-system-qemu.py [--llvm DIR]
"""

import argparse
import json
import struct
import subprocess
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent.parent / "crates/ppc-vp/tests/system"
LOG, DONE, SIZE = 0x10000, 0xFFFC, 0x4000


def assemble(llvm: Path) -> Path:
    image = HERE / "exceptions.bin"
    with tempfile.TemporaryDirectory() as tmp:
        obj = Path(tmp) / "exceptions.o"
        subprocess.run([llvm / "clang", "--target=powerpc-none-eabi", "-mcpu=750", "-c",
                        HERE / "exceptions.s", "-o", obj], check=True)
        sysroot = subprocess.run(["rustc", "--print", "sysroot"], check=True, capture_output=True,
                                 text=True).stdout.strip()
        lld = next(Path(sysroot).glob("lib/rustlib/*/bin/rust-lld"))
        elf = Path(tmp) / "exceptions.elf"
        subprocess.run([lld, "-flavor", "gnu", "-m", "elf32ppc", "--image-base=0", "-Ttext=0", "-e", "0",
                        obj, "-o", elf], check=True)
        subprocess.run([llvm / "llvm-objcopy", "-O", "binary", "-j", ".text", elf, image],
                       check=True)
        print(f"{image.name}: {image.stat().st_size} bytes")
    return image


def run(image: Path) -> bytes:
    with tempfile.TemporaryDirectory() as tmp:
        qemu = subprocess.Popen(
            ["qemu-system-ppc", "-M", "g3beige", "-cpu", "750", "-m", "64M", "-nodefaults",
             "-display", "none", "-serial", "none", "-monitor", "none", "-qmp", "stdio",
             "-device", f"loader,file={image},addr=0,cpu-num=0,force-raw=on"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

        def command(name: str, **arguments: object) -> None:
            qemu.stdin.write(json.dumps({"execute": name, "arguments": arguments}) + "\n")
            qemu.stdin.flush()
            while "return" not in (reply := json.loads(qemu.stdout.readline())):
                if "error" in reply:
                    raise SystemExit(reply["error"]["desc"])

        def memory(at: int, size: int) -> bytes:
            out = Path(tmp) / "memory"
            command("pmemsave", val=at, size=size, filename=str(out))
            return out.read_bytes()

        try:
            qemu.stdout.readline()  # its greeting
            command("qmp_capabilities")
            for _ in range(100):
                if memory(DONE, 4) != bytes(4):
                    break
                time.sleep(0.05)
            else:
                raise SystemExit("it does not come to its end; the log so far:\n"
                                 + text(memory(LOG, SIZE)))
            return memory(LOG, SIZE)
        finally:
            qemu.kill()
            qemu.wait()


def text(log: bytes) -> str:
    lines = [struct.unpack(">8I", log[at:at + 32]) for at in range(0, len(log), 32)]
    while lines and not any(lines[-1]):
        lines.pop()
    return "".join(" ".join(f"{word:08x}" for word in line) + "\n" for line in lines)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--llvm", type=Path, default=Path("/opt/homebrew/opt/llvm/bin"))
    image = assemble(parser.parse_args().llvm)
    log = text(run(image))
    head = "# From QEMU's 750, by tools/ppc-system-qemu.py: see exceptions.s.\n" \
           "# vector SRR0 SRR1 MSR DAR DSISR FPSCR r3\n"
    (HERE / "exceptions.log").write_text(head + log)
    print(f"exceptions.log: {log.count(chr(10))} cases")


if __name__ == "__main__":
    main()
