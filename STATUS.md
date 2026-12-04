# 开发状态

更新：2026-12-04。代码基线：`master` / `1398d80`。

## 当前阶段

内核会自己走完启动并进入用户态。`init` 拉起 `/sh`，串口上出现 shell 提示符。后续工作是把缺页、抢占和时间片补完整，并核对各系统调用的边界，而不是再把启动链路接起来。

启动顺序：`_boot` → `__kernel_entry` → 伙伴系统 → 高半区页表 → 设备 → PLIC → MINIX `/`、devfs `/dev`、tmpfs `/tmp`、ipcfs `/ipc` → 断点（陷阱里跳过）→ 按 `INIT_PATHS` 加载 ELF → 切到调度器栈 → 进入用户态。

`goethite_config::INIT_PATHS` 是 `/sbin/init`、`/etc/init`、`/bin/init`、`/init`。`scripts/run.sh` 把用户程序放在镜像根目录，所以命中的是 `/init`。

## 模块进度

| 范围 | 已接通 | 边界 |
| --- | --- | --- |
| 内存 | Sv39 高半区线性映射、伙伴系统、SLUB、地址空间、VMA、用户栈映像 | 用户 store 缺页会尝试 COW；失败或 load 缺页直接 panic |
| 设备 | 设备树、驱动注册、UART、virtio-blk / net / rng、PLIC、ramfb（fw_cfg） | 启动路径登记 UART、块设备、网卡、RNG、ramfb；本次只确认了块设备读根文件系统 |
| 文件系统 | VFS、MINIX v1 根、devfs、tmpfs、ipcfs，进程标准 I/O fd | 启动打印了四个挂载点；写入路径没有在这次启动里单独验证 |
| 用户程序 | ELF 装载、用户栈、`init` / `sh` / `ls` / `cat` / `echo` / `hello` / `reboot` / `msgsend` / `msgrecv` | `init` 循环 spawn 并 exec `/sh`，shell 退出后重启 |
| 调度 | 任务、运行队列、按线程组的内核栈、`sret` 恢复、休眠唤醒 | 定时器在有休眠任务到期时重新调度；没有通用时间片抢占 |
| 系统调用 | `crates/abi` 里的 `Syscall` 枚举都有分发臂，未知号返回 `ENOSYS` | 返回值写入 `a0`，`sepc` 按压缩指令长度前进 |
| 进程 | fork / execve / spawn / wait / exit、凭证、消息队列、共享内存、管道 | 单 hart 启动已切入第一个用户任务 |

## 本次启动核对

命令（使用该提交时已有的 debug 内核，镜像只读挂载）：

```bash
scripts/run.sh --no-build --snapshot --timeout 12
```

环境：本机 `qemu-system-riscv64`，OpenSBI v1.8.1，virt 单 hart，128 MiB，`workspace/minix.img`。`timeout` 退出码 124，串口在结束前出现：

```text
plic: 95 interrupt sources at 0xc000000, supervisor context 1
mounted minix v1 root filesystem
mounted devfs at /dev
mounted tmpfs at /tmp
mounted ipcfs at /ipc
breakpoint at 0xffffffc0802099e8
starting init: /init
[init] goethite init started
goethite shell (type 'help' for commands)
[root@goethite /]#
```

这次没有重跑宿主机测试和 `goethite-test-kernel`。

## 测试

默认 Cargo 目标是 RISC-V。宿主机测试：

```bash
cargo test --target x86_64-unknown-linux-gnu -p goethite-abi
```

覆盖范围见 [README.md](README.md) 的「测试」一节。QEMU 套件：

```bash
cargo build -p goethite-test-kernel --target riscv64gc-unknown-none-elf
qemu-system-riscv64 -machine virt -m 128M -smp 1 -nographic -bios default \
  -kernel target/riscv64gc-unknown-none-elf/debug/goethite-test-kernel
```

## 代码入口

- `kernel/src/main.rs`、`kernel/src/init.rs`：启动与挂载。
- `kernel/src/arch/riscv64/boot.rs`：低地址页表。
- `kernel/src/trap.rs`、`kernel/src/syscall/dispatch.rs`：陷阱与系统调用。
- `kernel/src/proc/exec.rs`、`kernel/src/proc/schedule.rs`：ELF、用户栈、调度。
- `kernel/src/fs.rs`、`crates/goethite-fs`、`crates/goethite-minix`：文件系统。
- `userland/src/bin/init.rs`、`userland/src/bin/sh.rs`：第一个用户进程和 shell。
- `scripts/run.sh`、`scripts/mkminix.py`、`scripts/img_put.py`：启动与镜像。

## 接续时注意

- 加载缺页和未解析的 store 缺页仍然 panic。
- 调度循环在没有可运行任务、也没有定时休眠时会尝试 SBI 关机。
- `workspace/` 被 Git 忽略。镜像留在 `workspace/minix.img`；生成器在受版本管理的 `scripts/mkminix.py`。
- 进度变化时改本页，并写上实际跑过的命令。
