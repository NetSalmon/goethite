#!/usr/bin/env python3
"""mkminix.py — 生成一个 MINIX v1 原始磁盘镜像，并把文件写入根目录。

用法：
    mkminix.py <out.img> [NAME=PATH ...]

`NAME` 是镜像根目录下的文件名（不超过 14 字节），`PATH` 是内容来源文件；
不带参数时默认写入 `hello`，内容为 "hello world\\n"。生成的是裸镜像（raw），
可直接作为 QEMU 的 virtio-blk 磁盘挂载。

文件可以跨多个 zone，并按 MINIX v1 的 inode 布局使用 7 个直接块、一级间接块
与二级间接块，因此可以放下 ELF 可执行文件（默认镜像 1 MiB）。

镜像布局与 Linux minix v1 一致：
    块 0:           引导块（全零）
    偏移 1024:      超级块（20 字节）
    块 2:           inode 位图
    块 2+imap:      zone 位图
    块 2+imap+zmap: inode 表（每个 inode 32 字节）
    之后:           数据块（zone）
"""
import struct
import sys

ZONE = 1024            # 一个 zone / 块的大小（字节）
NINODES = 256          # inode 数量
NAME_LEN = 14          # 文件名最大长度
MAGIC_V1_14 = 0x137F   # MINIX v1，14 字节文件名
NZONES = 4096          # 总 zone 数（镜像大小 = NZONES * ZONE = 4 MiB）

PTRS_PER_ZONE = ZONE // 2  # 间接块里的 zone 号数量（u16）

S_IFDIR = 0o040000
S_IFREG = 0o100000
MODE_DIR = S_IFDIR | 0o755
MODE_FILE = S_IFREG | 0o644


def ceil_div(a, b):
    return (a + b - 1) // b


def pack_inode(mode, size, zones, nlinks=1):
    z = list(zones) + [0] * (9 - len(zones))
    # mode, uid, size, mtime, gid, nlinks, zone[9]
    return struct.pack("<H H I I B B 9H", mode, 0, size, 0, 0, nlinks, *z)


def pack_dirent(ino, name):
    b = name.encode("ascii")
    assert len(b) <= NAME_LEN, f"name too long: {name}"
    return struct.pack("<H", ino) + b.ljust(NAME_LEN, b"\0")


def write_file(disk, data, alloc_zone):
    """把 `data` 分块写入新分配的 zone，返回 inode 的 zone[9] 数组。

    前 7 个 zone 号存放在 inode 的直接块；超出部分先放一级间接块（zone[7]，
    表项为数据块号），再超出则放二级间接块（zone[8]，表项为一级间接块号）。
    间接块本身也由 `alloc_zone` 分配并计入 zone 位图。
    """
    zones = [alloc_zone() for _ in range(ceil_div(len(data), ZONE))]

    for i, zone in enumerate(zones):
        chunk = data[i * ZONE:(i + 1) * ZONE]
        disk[zone * ZONE:zone * ZONE + len(chunk)] = chunk

    inode_zones = zones[:7]
    rest = zones[7:]

    if rest:
        # zone[7]：一级间接块，表项是数据块号。
        n = min(len(rest), PTRS_PER_ZONE)
        single = alloc_zone()
        table = struct.pack(f"<{n}H", *rest[:n])
        disk[single * ZONE:single * ZONE + len(table)] = table
        inode_zones.append(single)
        rest = rest[n:]

    if rest:
        # zone[8]：二级间接块，表项是一级间接块号。
        indirects = []
        while rest:
            n = min(len(rest), PTRS_PER_ZONE)
            indirect = alloc_zone()
            table = struct.pack(f"<{n}H", *rest[:n])
            disk[indirect * ZONE:indirect * ZONE + len(table)] = table
            indirects.append(indirect)
            rest = rest[n:]

        assert len(indirects) <= PTRS_PER_ZONE, "file too large for double indirect"
        double = alloc_zone()
        table = struct.pack(f"<{len(indirects)}H", *indirects)
        disk[double * ZONE:double * ZONE + len(table)] = table
        inode_zones.append(double)

    assert len(inode_zones) <= 9, "inode zone array overflow"
    return inode_zones


def main():
    args = sys.argv[1:]
    if not args:
        print(__doc__, file=sys.stderr)
        sys.exit(1)

    out_path, entries = args[0], args[1:]
    files = []
    if entries:
        for arg in entries:
            name, _, path = arg.partition("=")
            with open(path, "rb") as f:
                files.append((name, f.read()))
    else:
        files.append(("hello", b"hello world\n"))

    imap_blocks = ceil_div(NINODES, ZONE * 8)
    zmap_blocks = ceil_div(NZONES, ZONE * 8)
    inode_blocks = ceil_div(NINODES * 32, ZONE)
    first_data_zone = 2 + imap_blocks + zmap_blocks + inode_blocks

    disk = bytearray(NZONES * ZONE)
    next_zone = first_data_zone
    used_zones = []

    def alloc_zone():
        nonlocal next_zone
        assert next_zone < NZONES, "disk full"
        z = next_zone
        next_zone += 1
        used_zones.append(z)
        return z

    # 根目录（inode 1）占用一个数据块。
    root_zone = alloc_zone()

    # 各文件的数据块与间接块。
    file_zones = [write_file(disk, data, alloc_zone) for _, data in files]

    # 目录项：. / .. / 各文件。
    root_entries = pack_dirent(1, ".") + pack_dirent(1, "..")
    for i, (name, _) in enumerate(files):
        root_entries += pack_dirent(2 + i, name)
    disk[root_zone * ZONE:root_zone * ZONE + len(root_entries)] = root_entries

    # inode 位图：位 i 对应 inode i（位 0 保留），inode 1..2+len(files)-1。
    imap = bytearray(imap_blocks * ZONE)
    for ino in range(1, 2 + len(files)):
        imap[ino // 8] |= 1 << (ino % 8)
    disk[2 * ZONE:2 * ZONE + len(imap)] = imap

    # zone 位图：位 i 对应 zone first_data_zone - 1 + i。
    zmap = bytearray(zmap_blocks * ZONE)
    for z in used_zones:
        bit = z - first_data_zone + 1
        zmap[bit // 8] |= 1 << (bit % 8)
    disk[(2 + imap_blocks) * ZONE:(2 + imap_blocks) * ZONE + len(zmap)] = zmap

    # 超级块（偏移 1024）。
    sb = struct.pack(
        "<6H I2H",
        NINODES,
        NZONES,
        imap_blocks,
        zmap_blocks,
        first_data_zone,
        0,  # log_zone_size：zone_size = 1024
        0,  # max_size
        MAGIC_V1_14,
        0,  # state
    )
    disk[1024:1024 + len(sb)] = sb

    # inode 表。
    inode_table_offset = (2 + imap_blocks + zmap_blocks) * ZONE

    def write_inode(ino, mode, size, zones, nlinks=1):
        off = inode_table_offset + (ino - 1) * 32
        disk[off:off + 32] = pack_inode(mode, size, zones, nlinks)

    write_inode(1, MODE_DIR, len(root_entries), [root_zone], nlinks=2)
    for i, (name, data) in enumerate(files):
        write_inode(2 + i, MODE_FILE, len(data), file_zones[i])

    with open(out_path, "wb") as f:
        f.write(disk)
    print(f"wrote {out_path}: {len(disk)} bytes, {len(files)} file(s): "
          + ", ".join(f"{name} ({len(data)} B)" for name, data in files))


if __name__ == "__main__":
    main()
