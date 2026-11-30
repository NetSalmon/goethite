#!/usr/bin/env python3
"""img_put.py — 将宿主机文件直接写入 MINIX v1 原始磁盘镜像的指定路径。

无需 root 权限或 mount -o loop，直接读写 MINIX v1 镜像（兼容 V1_14 / V1_30）：
- 自动创建缺失的父目录（可用 --no-parents 禁用）
- 目标文件已存在时自动覆盖并回收旧数据块与间接块
- 支持大文件（直接块 + 一级间接块 + 二级间接块）及多块目录

用法示例：
    scripts/img_put.py ./foo.txt /foo.txt
    scripts/img_put.py ./target/.../ls /bin/ls --img workspace/minix.img
    scripts/img_put.py ./hello.txt /dir/sub/ --mode 0644
"""

from __future__ import annotations

import argparse
import os
import stat
import struct
import sys
import time
from dataclasses import dataclass
from pathlib import Path

MAGIC_V1_14 = 0x137F
MAGIC_V1_30 = 0x138F

S_IFMT = 0o170000
S_IFDIR = 0o040000
S_IFREG = 0o100000

INODE_STRUCT = struct.Struct("<HHIIBB9H")
SUPERBLOCK_STRUCT = struct.Struct("<6HI2H")
ROOT_INO = 1


def ceil_div(a: int, b: int) -> int:
    return (a + b - 1) // b


@dataclass
class DiskInode:
    mode: int
    uid: int
    size: int
    mtime: int
    gid: int
    nlinks: int
    zones: list[int]

    @property
    def is_dir(self) -> bool:
        return (self.mode & S_IFMT) == S_IFDIR

    @property
    def is_reg(self) -> bool:
        return (self.mode & S_IFMT) == S_IFREG


class MinixImage:
    def __init__(self, data: bytearray) -> None:
        self.disk = data
        if len(self.disk) < 1024 + SUPERBLOCK_STRUCT.size:
            raise ValueError("镜像文件过小，无法读取 MINIX 超级块")

        (
            self.ninodes,
            self.nzones,
            self.imap_blocks,
            self.zmap_blocks,
            self.first_data_zone,
            self.log_zone_size,
            self.max_size,
            self.magic,
            self.state,
        ) = SUPERBLOCK_STRUCT.unpack_from(self.disk, 1024)

        if self.magic == MAGIC_V1_14:
            self.name_len = 14
        elif self.magic == MAGIC_V1_30:
            self.name_len = 30
        else:
            raise ValueError(f"不支持的 MINIX 魔数: 0x{self.magic:04x}")

        self.zone_size = 1024 << self.log_zone_size
        self.entry_size = 2 + self.name_len
        self.ptrs_per_zone = self.zone_size // 2

        expected_size = self.nzones * self.zone_size
        if len(self.disk) < expected_size:
            raise ValueError(
                f"镜像大小 ({len(self.disk)} B) 小于超级块声明的大小 ({expected_size} B)"
            )

        self.imap_offset = 2 * self.zone_size
        self.zmap_offset = (2 + self.imap_blocks) * self.zone_size
        self.inode_table_offset = (
            2 + self.imap_blocks + self.zmap_blocks
        ) * self.zone_size

    # ---- 位图操作 ----

    def _get_bit(self, base: int, bit: int) -> bool:
        return bool(self.disk[base + bit // 8] & (1 << (bit % 8)))

    def _set_bit(self, base: int, bit: int) -> None:
        self.disk[base + bit // 8] |= 1 << (bit % 8)

    def _clear_bit(self, base: int, bit: int) -> None:
        self.disk[base + bit // 8] &= ~(1 << (bit % 8))

    def alloc_inode(self) -> int:
        # inode 编号从 1 开始（位 0 保留）
        max_bits = min(self.ninodes, self.imap_blocks * self.zone_size * 8 - 1)
        for ino in range(1, max_bits + 1):
            if not self._get_bit(self.imap_offset, ino):
                self._set_bit(self.imap_offset, ino)
                return ino
        raise RuntimeError("镜像 inode 已耗尽")

    def alloc_zone(self) -> int:
        # 位 i 对应 zone = first_data_zone - 1 + i（位 0 保留）
        max_zones = min(
            self.nzones,
            self.first_data_zone + self.zmap_blocks * self.zone_size * 8 - 1,
        )
        for z in range(self.first_data_zone, max_zones):
            bit = z - self.first_data_zone + 1
            if not self._get_bit(self.zmap_offset, bit):
                self._set_bit(self.zmap_offset, bit)
                start = z * self.zone_size
                self.disk[start : start + self.zone_size] = b"\x00" * self.zone_size
                return z
        raise RuntimeError("镜像磁盘空间已满（无可用 zone）")

    def free_zone(self, z: int) -> None:
        if self.first_data_zone <= z < self.nzones:
            bit = z - self.first_data_zone + 1
            self._clear_bit(self.zmap_offset, bit)

    # ---- Inode 操作 ----

    def read_inode(self, ino: int) -> DiskInode:
        if not (1 <= ino <= self.ninodes):
            raise ValueError(f"非法 inode 号: {ino}")
        off = self.inode_table_offset + (ino - 1) * INODE_STRUCT.size
        fields = INODE_STRUCT.unpack_from(self.disk, off)
        return DiskInode(
            mode=fields[0],
            uid=fields[1],
            size=fields[2],
            mtime=fields[3],
            gid=fields[4],
            nlinks=fields[5],
            zones=list(fields[6:15]),
        )

    def write_inode(self, ino: int, inode: DiskInode) -> None:
        if not (1 <= ino <= self.ninodes):
            raise ValueError(f"非法 inode 号: {ino}")
        z = (inode.zones + [0] * 9)[:9]
        off = self.inode_table_offset + (ino - 1) * INODE_STRUCT.size
        INODE_STRUCT.pack_into(
            self.disk,
            off,
            inode.mode,
            inode.uid,
            inode.size,
            inode.mtime,
            inode.gid,
            inode.nlinks,
            *z,
        )

    # ---- 数据块读写与回收 ----

    def _read_zone_ptrs(self, zone: int) -> list[int]:
        start = zone * self.zone_size
        return list(
            struct.unpack_from(f"<{self.ptrs_per_zone}H", self.disk, start)
        )

    def _collect_data_zones(self, inode: DiskInode) -> list[int]:
        data_zones: list[int] = []
        # 7 个直接块
        for z in inode.zones[:7]:
            if z:
                data_zones.append(z)
        # 一级间接块
        if inode.zones[7]:
            for z in self._read_zone_ptrs(inode.zones[7]):
                if z:
                    data_zones.append(z)
        # 二级间接块
        if inode.zones[8]:
            for indirect in self._read_zone_ptrs(inode.zones[8]):
                if indirect:
                    for z in self._read_zone_ptrs(indirect):
                        if z:
                            data_zones.append(z)
        return data_zones

    def free_inode_zones(self, inode: DiskInode) -> None:
        for z in inode.zones[:7]:
            if z:
                self.free_zone(z)
        if inode.zones[7]:
            for z in self._read_zone_ptrs(inode.zones[7]):
                if z:
                    self.free_zone(z)
            self.free_zone(inode.zones[7])
        if inode.zones[8]:
            for indirect in self._read_zone_ptrs(inode.zones[8]):
                if indirect:
                    for z in self._read_zone_ptrs(indirect):
                        if z:
                            self.free_zone(z)
                    self.free_zone(indirect)
            self.free_zone(inode.zones[8])
        inode.zones = [0] * 9
        inode.size = 0

    def read_data(self, inode: DiskInode) -> bytes:
        out = bytearray()
        remaining = inode.size
        for z in self._collect_data_zones(inode):
            if remaining <= 0:
                break
            take = min(remaining, self.zone_size)
            start = z * self.zone_size
            out.extend(self.disk[start : start + take])
            remaining -= take
        return bytes(out)

    def write_data(self, data: bytes) -> list[int]:
        num_zones = ceil_div(len(data), self.zone_size) if data else 0
        zones = [self.alloc_zone() for _ in range(num_zones)]

        for i, z in enumerate(zones):
            chunk = data[i * self.zone_size : (i + 1) * self.zone_size]
            start = z * self.zone_size
            self.disk[start : start + len(chunk)] = chunk

        inode_zones = [0] * 9
        for i, z in enumerate(zones[:7]):
            inode_zones[i] = z

        rest = zones[7:]
        if rest:
            n = min(len(rest), self.ptrs_per_zone)
            single = self.alloc_zone()
            struct.pack_into(f"<{n}H", self.disk, single * self.zone_size, *rest[:n])
            inode_zones[7] = single
            rest = rest[n:]

        if rest:
            indirects: list[int] = []
            while rest:
                n = min(len(rest), self.ptrs_per_zone)
                indirect = self.alloc_zone()
                struct.pack_into(
                    f"<{n}H", self.disk, indirect * self.zone_size, *rest[:n]
                )
                indirects.append(indirect)
                rest = rest[n:]

            if len(indirects) > self.ptrs_per_zone:
                raise ValueError("文件过大，超出 MINIX v1 二级间接块上限")

            double = self.alloc_zone()
            struct.pack_into(
                f"<{len(indirects)}H",
                self.disk,
                double * self.zone_size,
                *indirects,
            )
            inode_zones[8] = double

        return inode_zones

    # ---- 目录操作 ----

    def _pack_dirent(self, ino: int, name: str) -> bytes:
        raw = name.encode("ascii")
        if len(raw) == 0 or len(raw) > self.name_len:
            raise ValueError(
                f"文件名 '{name}' 长度不合法（需为 1..={self.name_len} 字节 ASCII）"
            )
        return struct.pack("<H", ino) + raw.ljust(self.name_len, b"\x00")

    def _iter_dirents(self, dir_inode: DiskInode):
        buf = self.read_data(dir_inode)
        count = len(buf) // self.entry_size
        for idx in range(count):
            off = idx * self.entry_size
            ino = struct.unpack_from("<H", buf, off)[0]
            name_bytes = buf[off + 2 : off + self.entry_size].split(b"\x00", 1)[0]
            name = name_bytes.decode("ascii", errors="ignore")
            yield idx, ino, name

    def lookup(self, dir_ino: int, name: str) -> int | None:
        dir_inode = self.read_inode(dir_ino)
        if not dir_inode.is_dir:
            raise NotADirectoryError(f"inode {dir_ino} 不是目录")
        for _, ino, entry_name in self._iter_dirents(dir_inode):
            if ino != 0 and entry_name == name:
                return ino
        return None

    def _add_dirent(self, dir_ino: int, name: str, child_ino: int) -> None:
        dir_inode = self.read_inode(dir_ino)
        if not dir_inode.is_dir:
            raise NotADirectoryError(f"inode {dir_ino} 不是目录")

        entry = self._pack_dirent(child_ino, name)
        buf = bytearray(self.read_data(dir_inode))

        # 优先复用空闲槽位（ino == 0）
        placed = False
        for off in range(0, len(buf) - self.entry_size + 1, self.entry_size):
            if struct.unpack_from("<H", buf, off)[0] == 0:
                buf[off : off + self.entry_size] = entry
                placed = True
                break
        if not placed:
            buf.extend(entry)

        self.free_inode_zones(dir_inode)
        dir_inode.zones = self.write_data(bytes(buf))
        dir_inode.size = len(buf)
        dir_inode.mtime = int(time.time())
        self.write_inode(dir_ino, dir_inode)

    def mkdir(self, parent_ino: int, name: str) -> int:
        existing = self.lookup(parent_ino, name)
        if existing is not None:
            inode = self.read_inode(existing)
            if not inode.is_dir:
                raise FileExistsError(f"路径分量 '{name}' 已存在且不是目录")
            return existing

        new_ino = self.alloc_inode()
        entries = self._pack_dirent(new_ino, ".") + self._pack_dirent(parent_ino, "..")
        zones = self.write_data(entries)
        now = int(time.time())

        self.write_inode(
            new_ino,
            DiskInode(
                mode=S_IFDIR | 0o755,
                uid=0,
                size=len(entries),
                mtime=now,
                gid=0,
                nlinks=2,
                zones=zones,
            ),
        )
        self._add_dirent(parent_ino, name, new_ino)

        # 子目录的 ".." 增加了父目录的链接计数
        parent_inode = self.read_inode(parent_ino)
        parent_inode.nlinks = min(parent_inode.nlinks + 1, 255)
        self.write_inode(parent_ino, parent_inode)
        return new_ino

    # ---- 高层写入接口 ----

    def put_file(
        self,
        dest_path: str,
        content: bytes,
        mode: int = 0o644,
        create_parents: bool = True,
    ) -> tuple[int, bool]:
        """将 `content` 写入镜像内绝对路径 `dest_path`。

        返回 `(ino, overwritten)`。
        """
        parts = [p for p in dest_path.split("/") if p not in ("", ".")]
        if not parts or any(p == ".." for p in parts):
            raise ValueError(f"非法的镜像目标路径: '{dest_path}'")

        *dir_parts, filename = parts

        cur_ino = ROOT_INO
        for seg in dir_parts:
            nxt = self.lookup(cur_ino, seg)
            if nxt is None:
                if not create_parents:
                    raise FileNotFoundError(f"父目录不存在: '{seg}'")
                cur_ino = self.mkdir(cur_ino, seg)
            else:
                if not self.read_inode(nxt).is_dir:
                    raise NotADirectoryError(f"路径分量 '{seg}' 不是目录")
                cur_ino = nxt

        now = int(time.time())
        file_mode = S_IFREG | (mode & 0o7777)
        existing = self.lookup(cur_ino, filename)

        if existing is not None:
            inode = self.read_inode(existing)
            if inode.is_dir:
                raise IsADirectoryError(f"目标路径 '{dest_path}' 是一个目录")
            self.free_inode_zones(inode)
            inode.zones = self.write_data(content)
            inode.size = len(content)
            inode.mode = file_mode
            inode.mtime = now
            self.write_inode(existing, inode)
            return existing, True

        new_ino = self.alloc_inode()
        zones = self.write_data(content)
        self.write_inode(
            new_ino,
            DiskInode(
                mode=file_mode,
                uid=0,
                size=len(content),
                mtime=now,
                gid=0,
                nlinks=1,
                zones=zones,
            ),
        )
        self._add_dirent(cur_ino, filename, new_ino)
        return new_ino, False


def normalize_dest(dest: str, src_name: str | None) -> str:
    if not dest.startswith("/"):
        dest = "/" + dest
    if dest.endswith("/"):
        if not src_name:
            raise ValueError("从标准输入读取时，目标路径不能以 '/' 结尾")
        dest = dest + src_name
    return dest


def parse_mode(text: str) -> int:
    try:
        return int(text, 8)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"无效的八进制权限: '{text}'") from exc


def main() -> None:
    default_img = Path(__file__).resolve().parent.parent / "workspace" / "minix.img"

    parser = argparse.ArgumentParser(
        description="将宿主机文件写入 MINIX v1 原始镜像的指定路径"
    )
    parser.add_argument(
        "src",
        help="宿主机源文件路径（传 '-' 表示从标准输入读取）",
    )
    parser.add_argument(
        "dest",
        help="镜像内目标路径（例如 /bin/ls、/etc/motd；以 '/' 结尾时自动拼接源文件名）",
    )
    parser.add_argument(
        "--img",
        type=Path,
        default=default_img,
        help=f"MINIX v1 镜像路径（默认: {default_img}）",
    )
    parser.add_argument(
        "--mode",
        type=parse_mode,
        default=None,
        help="八进制文件权限（默认按源文件是否可执行自动选择 0755/0644）",
    )
    parser.add_argument(
        "--no-parents",
        action="store_true",
        help="父目录不存在时报错，不自动创建",
    )
    args = parser.parse_args()

    if not args.img.is_file():
        print(f"错误: 镜像文件不存在: {args.img}", file=sys.stderr)
        sys.exit(1)

    if args.src == "-":
        content = sys.stdin.buffer.read()
        src_name = None
        mode = 0o644 if args.mode is None else args.mode
    else:
        src_path = Path(args.src)
        if not src_path.is_file():
            print(f"错误: 源文件不存在或不是普通文件: {src_path}", file=sys.stderr)
            sys.exit(1)
        content = src_path.read_bytes()
        src_name = src_path.name
        if args.mode is None:
            st_mode = src_path.stat().st_mode
            mode = 0o755 if (st_mode & (stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)) else 0o644
        else:
            mode = args.mode

    dest = normalize_dest(args.dest, src_name)

    try:
        img = MinixImage(bytearray(args.img.read_bytes()))
        ino, overwritten = img.put_file(
            dest,
            content,
            mode=mode,
            create_parents=not args.no_parents,
        )
    except Exception as exc:
        print(f"错误: {exc}", file=sys.stderr)
        sys.exit(1)

    tmp_path = args.img.with_suffix(args.img.suffix + ".tmp")
    tmp_path.write_bytes(img.disk)
    os.replace(tmp_path, args.img)

    action = "覆盖" if overwritten else "写入"
    print(
        f"已{action} {args.img}:{dest} "
        f"(ino={ino}, size={len(content)} B, mode={oct(mode)[2:]})"
    )


if __name__ == "__main__":
    main()
