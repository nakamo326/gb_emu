#!/usr/bin/env python3
"""ELF の .xip 区画が空であることを確かめる。

GB の SD カード版は、ROM を内蔵 Flash へ書いている間 Flash を読めないので、Flash に残る .xip にコードや定数があると止まる。
"""

import struct
import sys


def section_sizes(elf: bytes) -> dict[str, int]:
    """32bit リトルエンディアンの ELF の、区画の名前と大きさ。"""
    if elf[:6] != b"\x7fELF\x01\x01":
        raise ValueError("32bit リトルエンディアンの ELF ではない")
    table = struct.unpack_from("<I", elf, 0x20)[0]
    entry_size, count, names = struct.unpack_from("<HHH", elf, 0x2E)
    sections = [struct.unpack_from("<10I", elf, table + i * entry_size) for i in range(count)]
    strings = sections[names][4]
    return {elf[strings + s[0] : elf.index(b"\0", strings + s[0])].decode(): s[5] for s in sections}


if __name__ == "__main__":
    with open(sys.argv[1], "rb") as f:
        sizes = section_sizes(f.read())
    if ".text" not in sizes:
        sys.exit(f"{sys.argv[1]}: .text がない")
    if size := sizes.get(".xip", 0):
        sys.exit(f"{sys.argv[1]}: .xip に {size} バイトある。Flash の書き換え中に読むと止まる")
