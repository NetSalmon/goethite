<img src="assets/logo.svg" alt="Goethite logo" height="38"/>

# Goethite

当前进度和启动核对见 [STATUS.md](STATUS.md)。

面向 RISC-V 64（`riscv64gc`）的宏内核，`#![no_std]` / `#![no_main]`，跑在 QEMU virt 的 OpenSBI 之上。目标是 rCore / uCore
风格的单体式教学内核：MINIX v1 根文件系统、virtio、ELF 加载、进程与系统调用。当前按单 hart 使用。

## 架构概览

仓库是一个 Cargo 虚拟 workspace。内核是 `kernel/` 里的 bin crate `goethite`，硬件抽象、文件系统和用户态运行时拆在 `crates/`
与 `userland/`。

### 内核：`kernel/`

| 模块                     | 职责                                                                       |
|--------------------------|----------------------------------------------------------------------------|
| `main.rs`                | 入口 `__kernel_entry` / `main`：内存、设备、文件系统，然后加载 init        |
| `arch/riscv64/`          | 低地址启动页表（`boot`）、内核栈切换（`switch`）、陷阱入口（`trap_entry`） |
| `mm/`                    | 页表、伙伴系统、SLUB、地址空间、`PageBox` / `PageArc`、VMA                 |
| `device/`                | 设备树、驱动注册、UART、PLIC、virtio-blk / net / rng、ramfb（经 fw_cfg）   |
| `fs/`                    | 把 VFS、MINIX、devfs、tmpfs、ipcfs 接进内核                                |
| `proc/`                  | 任务、凭证、ELF 加载（`exec`）、调度                                       |
| `syscall/`               | 按 `a7` 分发系统调用                                                       |
| `trap.rs`                | 断点、ecall、缺页、外部中断与定时器                                        |
| `link-scripts/linker.ld` | 低地址启动段 + 高半区段，`ENTRY(_boot)`，加载地址 `0x8020_0000`            |

### 外围 crate

| crate                                      | 职责                                                                                 |
|--------------------------------------------|--------------------------------------------------------------------------------------|
| `goethite-abi`                             | 系统调用号、`Errno`、标志位；内核与用户态共用                                        |
| `goethite-syscall`                         | 用户态 `ecall` 封装                                                                  |
| `goethite-config`                          | 编译期常量：CPU、内存布局、任务、链接符号、virtio                                    |
| `goethite-riscv64`                         | 地址类型、CSR / 寄存器、SBI                                                          |
| `goethite-riscv64-asm`                     | 指令编码，陷阱返回时按真实指令长度前进 PC                                            |
| `goethite-console`                         | `print` / `println`，经 SBI 调试控制台                                               |
| `goethite-sync`                            | `LazyLock`、`OnceLock`、`PerCpu`、`RwLock`、`SpinLock`                               |
| `goethite-macros` / `goethite-macros-impl` | `bits!`、`numeric!`、`lazy!`、`load_symbol!` 等                                      |
| `goethite-elf`                             | ELF64 文件头与程序头                                                                 |
| `goethite-stack`                           | 用户栈映像（argv / env / auxv）                                                      |
| `goethite-fs`                              | VFS 类型与路径                                                                       |
| `goethite-minix`                           | MINIX v1                                                                             |
| `goethite-tmpfs`                           | tmpfs                                                                                |
| `goethite-id-alloc`                        | 两级 ID 分配（major/minor）                                                          |
| `goethite-intrusive-list`                  | 侵入式链表                                                                           |
| `goethite-bitmap`                          | 位图，MINIX 的 inode / zone 分配使用                                                 |
| `goethite-dashmap`                         | 分片并发映射                                                                         |
| `goethite-test`                            | `no_std` 测试框架                                                                    |
| `goethite-test-kernel`                     | 在 QEMU 里跑硬件相关测试的小内核                                                     |
| `goethite-userland`                        | 用户程序：`init`、`sh`、`ls`、`cat`、`echo`、`hello`、`reboot`、`msgsend`、`msgrecv` |
| `goethite-librs`                           | 用户态 Rust 运行时（堆、环境变量）                                                   |
| `goethite-libc`                            | 小 libc（分配、字符串、stdio、unistd）                                               |

## 目录结构

```text
.
├── Cargo.toml                 # 虚拟 workspace
├── kernel/                    # 内核 bin crate goethite
├── crates/                    # 外围 crate
├── userland/                  # 用户程序、librs、libc
├── scripts/
│   ├── run.sh                 # 构建并启动 QEMU
│   ├── mkminix.py             # 生成 MINIX v1 根文件系统镜像
│   └── img_put.py             # 往已有镜像里写文件
├── workspace/                 # 本地调试文件（Git 忽略）：minix.img、可选的 qemu.dtb / qemu.dts
└── assets/logo.svg
```

## 构建

默认目标是 `riscv64gc-unknown-none-elf`（`.cargo/config.toml`）。链接脚本由各包的 `build.rs` 注入，内核用
`kernel/src/link-scripts/linker.ld`，用户程序用 `userland/src/link-scripts/userland.ld`。

```bash
rustup target add riscv64gc-unknown-none-elf
cargo build -p goethite
cargo build -p goethite-userland --bins
```

## 运行

```bash
scripts/run.sh                 # 构建内核；缺少镜像时顺带构建用户程序并生成 workspace/minix.img
scripts/run.sh --release
scripts/run.sh --rebuild-img   # 重新打包用户程序
scripts/run.sh --gdb           # QEMU -s -S，监听 tcp::1234
scripts/run.sh --snapshot      # 不把磁盘写入镜像
scripts/run.sh --timeout 12    # 到时退出；内核自己不会关机，timeout 的退出码 124 是预期的
```

默认 QEMU virt、128 MiB、1 个 hart、OpenSBI、现代 virtio-mmio。`QEMU`、`MEM`、`SMP` 可以改模拟器、内存和核数。

镜像工具：

```bash
python3 scripts/mkminix.py workspace/minix.img init=path/to/init sh=path/to/sh
python3 scripts/img_put.py ./motd /motd --img workspace/minix.img
```

`mkminix.py` 生成 4 MiB 的 MINIX v1 裸镜像。不带 `NAME=PATH` 时写入内容为 `hello world` 的 `/hello`。

## 测试

宿主机测试是各 crate 的 `tests/*.rs`，必须换到本机目标，否则会沿用 RISC-V：

```bash
cargo test --target x86_64-unknown-linux-gnu -p goethite-abi
```

有宿主机测试的包：`goethite-abi`、`goethite-bitmap`、`goethite-config`、`goethite-dashmap`、`goethite-elf`、`goethite-fs`、
`goethite-id-alloc`、`goethite-intrusive-list`、`goethite-libc`、`goethite-librs`、`goethite-macros`、`goethite-minix`、
`goethite-riscv64`、`goethite-riscv64-asm`、`goethite-stack`、`goethite-sync`、`goethite-test`、`goethite-tmpfs`。
`goethite-riscv64` 在非 RISC-V 目标上提供寄存器数值桩。

QEMU 测试构建 `goethite-test-kernel`，套件来自 `goethite-riscv64`、`goethite-sync`、`goethite-console`。退出走 SiFive test
finisher，汇总行是 `GOETHITE_TEST_SUMMARY passed=N failed=M ignored=K`。编译期可用 `GOETHITE_TEST_FILTER` 按名字过滤。

```bash
cargo build -p goethite-test-kernel --target riscv64gc-unknown-none-elf
qemu-system-riscv64 -machine virt -m 128M -smp 1 -nographic -bios default \
  -kernel target/riscv64gc-unknown-none-elf/debug/goethite-test-kernel
```

## 约定

- 启动分两段：低地址 MMU 关闭（`arch/riscv64/boot.rs`），高地址 Sv39 打开后进入 `main`。
- 各子系统用 `thiserror` 定义错误，并用 `From` 向上汇合。
- `bits!` / `numeric!` 生成位域和新整数类型。`PageBox` / `PageArc` 用类型状态区分未初始化与已初始化内存。
- 优先用 workspace 里已有的 crate，不为单点功能加第三方依赖。

## 许可

GPL-3.0-or-later（见 `LICENSE`）。第三方许可由 `about.toml` 描述，生成页是 `licenses.html`（
`cargo about generate about.hbs > licenses.html`）。
