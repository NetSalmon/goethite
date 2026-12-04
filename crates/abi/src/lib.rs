#![no_std]
#![allow(unused)]

//! goethite 内核的系统调用接口雏形。
//!
//! 本 crate 只刻画「即将落地的系统调用接口的形状」，不包含具体实现：
//!
//! - [`PosixErrno`]：以 Linux/POSIX 惯例为蓝本的错误码包装类型。由 `numeric!` 宏生成的
//!   `#[repr(transparent)]` 新类型，底层为 [`i64`]；数值 `0` 表示成功、非 `0`（取负）
//!   表示错误（如 `-EINVAL`、`-ENOENT`）。当前大括号内尚未声明具体常量。
//! - [`Syscall`]：用 Rust 类型安全地描述各底层 syscall 的入参与语义，便于将来
//!   在内核里按 syscall number 分发。
//!

use goethite_macros::{bits, numeric};

numeric! {
    pub enum PosixErrno : i64 {
        EPERM = 1,          // Operation not permitted
        ENOENT = 2,         // No such file or directory
        ESRCH = 3,          // No such process
        EINTR = 4,          // Interrupted system call
        EIO = 5,            // Input/output error
        ENXIO = 6,          // No such device or address
        E2BIG = 7,          // Argument list too long
        ENOEXEC = 8,        // Exec format error
        EBADF = 9,          // Bad file descriptor
        ECHILD = 10,        // No child processes
        EAGAIN = 11,        // Resource temporarily unavailable
        EWOULDBLOCK = 11,   // Operation would block (same as EAGAIN)
        ENOMEM = 12,        // Cannot allocate memory
        EACCES = 13,        // Permission denied
        EFAULT = 14,        // Bad address
        ENOTBLK = 15,       // Block device required
        EBUSY = 16,         // Device or resource busy
        EEXIST = 17,        // File exists
        EXDEV = 18,         // Invalid cross-device link
        ENODEV = 19,        // No such device
        ENOTDIR = 20,       // Not a directory
        EISDIR = 21,        // Is a directory
        EINVAL = 22,        // Invalid argument
        ENFILE = 23,        // Too many open files in system
        EMFILE = 24,        // Too many open files
        ENOTTY = 25,        // Inappropriate ioctl for device
        ETXTBSY = 26,       // Text file busy
        EFBIG = 27,         // File too large
        ENOSPC = 28,        // No space left on device
        ESPIPE = 29,        // Illegal seek
        EROFS = 30,         // Read-only file system
        EMLINK = 31,        // Too many links
        EPIPE = 32,         // Broken pipe
        EDOM = 33,          // Numerical argument out of domain
        ERANGE = 34,        // Numerical result out of range
        EDEADLK = 35,       // Resource deadlock avoided
        EDEADLOCK = 35,     // Resource deadlock avoided (same as EDEADLK)
        ENAMETOOLONG = 36,  // File name too long
        ENOLCK = 37,        // No locks available
        ENOSYS = 38,        // Function not implemented
        ENOTEMPTY = 39,     // Directory not empty
        ELOOP = 40,         // Too many levels of symbolic links
        ENOMSG = 42,        // No message of desired type
        EIDRM = 43,         // Identifier removed
        ECHRNG = 44,        // Channel number out of range
        EL2NSYNC = 45,      // Level 2 not synchronized
        EL3HLT = 46,        // Level 3 halted
        EL3RST = 47,        // Level 3 reset
        ELNRNG = 48,        // Link number out of range
        EUNATCH = 49,       // Protocol driver not attached
        ENOCSI = 50,        // No CSI structure available
        EL2HLT = 51,        // Level 2 halted
        EBADE = 52,         // Invalid exchange
        EBADR = 53,         // Invalid request descriptor
        EXFULL = 54,        // Exchange full
        ENOANO = 55,        // No anode
        EBADRQC = 56,       // Invalid request code
        EBADSLT = 57,       // Invalid slot
        EBFONT = 59,        // Bad font file format
        ENOSTR = 60,        // Device not a stream
        ENODATA = 61,       // No data available
        ETIME = 62,         // Timer expired
        ENOSR = 63,         // Out of streams resources
        ENONET = 64,        // Machine is not on the network
        ENOPKG = 65,        // Package not installed
        EREMOTE = 66,       // Object is remote
        ENOLINK = 67,       // Link has been severed
        EADV = 68,          // Advertise error
        ESRMNT = 69,        // Srmount error
        ECOMM = 70,         // Communication error on send
        EPROTO = 71,        // Protocol error
        EMULTIHOP = 72,     // Multihop attempted
        EDOTDOT = 73,       // RFS specific error
        EBADMSG = 74,       // Bad message
        EOVERFLOW = 75,     // Value too large for defined data type
        ENOTUNIQ = 76,      // Name not unique on network
        EBADFD = 77,        // File descriptor in bad state
        EREMCHG = 78,       // Remote address changed
        ELIBACC = 79,       // Can not access a needed shared library
        ELIBBAD = 80,       // Accessing a corrupted shared library
        ELIBSCN = 81,       // .lib section in a.out corrupted
        ELIBMAX = 82,       // Attempting to link in too many shared libraries
        ELIBEXEC = 83,      // Cannot exec a shared library directly
        EILSEQ = 84,        // Invalid or incomplete multibyte or wide character
        ERESTART = 85,      // Interrupted system call should be restarted
        ESTRPIPE = 86,      // Streams pipe error
        EUSERS = 87,        // Too many users
        ENOTSOCK = 88,      // Socket operation on non-socket
        EDESTADDRREQ = 89,  // Destination address required
        EMSGSIZE = 90,      // Message too long
        EPROTOTYPE = 91,    // Protocol wrong type for socket
        ENOPROTOOPT = 92,   // Protocol not available
        EPROTONOSUPPORT = 93,// Protocol not supported
        ESOCKTNOSUPPORT = 94,// Socket type not supported
        EOPNOTSUPP = 95,    // Operation not supported on transport endpoint
        ENOTSUP = 95,       // Operation not supported
        EPFNOSUPPORT = 96,  // Protocol family not supported
        EAFNOSUPPORT = 97,  // Address family not supported by protocol
        EADDRINUSE = 98,    // Address already in use
        EADDRNOTAVAIL = 99, // Cannot assign requested address
        ENETDOWN = 100,     // Network is down
        ENETUNREACH = 101,  // Network is unreachable
        ENETRESET = 102,    // Network dropped connection on reset
        ECONNABORTED = 103, // Software caused connection abort
        ECONNRESET = 104,   // Connection reset by peer
        ENOBUFS = 105,      // No buffer space available
        EISCONN = 106,      // Transport endpoint is already connected
        ENOTCONN = 107,     // Transport endpoint is not connected
        ESHUTDOWN = 108,    // Cannot send after transport endpoint shutdown
        ETOOMANYREFS = 109, // Too many references: cannot splice
        ETIMEDOUT = 110,    // Connection timed out
        ECONNREFUSED = 111, // Connection refused
        EHOSTDOWN = 112,    // Host is down
        EHOSTUNREACH = 113, // No route to host
        EALREADY = 114,     // Operation already in progress
        EINPROGRESS = 115,  // Operation now in progress
        ESTALE = 116,       // Stale file handle
        EUCLEAN = 117,      // Structure needs cleaning
        ENOTNAM = 118,      // Not a XENIX named type file
        ENAVAIL = 119,      // No XENIX semaphores available
        EISNAM = 120,       // Is a named type file
        EREMOTEIO = 121,    // Remote I/O error
        EDQUOT = 122,       // Disk quota exceeded
        ENOMEDIUM = 123,    // No medium found
        EMEDIUMTYPE = 124,  // Wrong medium type
        ECANCELED = 125,    // Operation canceled
        ENOKEY = 126,       // Required key not available
        EKEYEXPIRED = 127,  // Key has expired
        EKEYREVOKED = 128,  // Key has been revoked
        EKEYREJECTED = 129, // Key was rejected by service
        EOWNERDEAD = 130,   // Owner died
        ENOTRECOVERABLE = 131,// State not recoverable
        ERFKILL = 132,      // Operation not possible due to RF-kill
        EHWPOISON = 133,    // Memory page has hardware error
    }
}

pub type SyscallResult<T> = Result<T, PosixErrno>;
pub type Fd = usize;

bits! {
    // `fork` 的细粒度资源控制标志（类似 Linux `clone` 语义）：
    // - share_vm (bit 0)：共享同一虚拟地址空间（页表与 VMA）；不置位则按 COW 复制独立地址空间
    // - share_files (bit 1)：共享文件描述符表；不置位则克隆一份独立 fd 表
    // - share_tgid (bit 2)：加入父任务的线程组（同 tgid，即新建线程）；不置位则分配新 tgid（新建进程）
    // - share_stack (bit 3)：共享内核栈；不置位则为子任务分配独立内核栈
    pub type ForkFlags : u64 {
        share_vm: 0,
        share_files: 1,
        share_tgid: 2,
        share_stack: 3,
    }
}

impl ForkFlags {
    /// 创建独立进程的标准标志：COW 独立地址空间、独立 fd 表、新 tgid、独立内核栈。
    pub const fn process() -> Self {
        Self::new()
    }

    /// 创建同进程新线程的标准标志：共享地址空间、共享 fd 表、共享 tgid、独立内核栈。
    pub fn thread() -> Self {
        Self::builder()
            .set_share_vm(true)
            .set_share_files(true)
            .set_share_tgid(true)
            .build()
    }
}

/// 系统调用接口的形状。
///
/// 用 Rust 的类型系统把各个底层 syscall 的参数固化下来，方便将来在内核里
/// 按 syscall number 分发到具体实现。各方法的语义按 Linux/POSIX 惯例描述，
/// 这只是接口约定，不代表内核已经实现了这些系统调用；方法签名也未预先定死
/// 返回值，由实现层决定如何表达结果。
pub trait SyscallOps {
    /// 打开一个文件（Linux `open`）。
    ///
    /// 按路径、打开标志与权限模式打开文件，成功返回文件描述符（fd），失败返回错误码。
    fn open(path: &str, flags: u32, mode: u16) -> SyscallResult<Fd> {
        Err(PosixErrno::ENOSYS)
    }

    /// 关闭文件描述符 `fd`（Linux `close`）。
    ///
    /// 释放 `fd` 对应打开文件资源；后续对同一 `fd` 的访问应失败。返回 `0` 表示
    /// 成功，负错误码表示失败。
    fn close(fd: usize) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 从 `fd` 读取数据到 `buf`（Linux `read`）。
    ///
    /// 最多读 `buf` 长度字节；返回实际读到的字节数，读到文件尾返回 `0`，
    /// 出错返回负错误码。是否有数据可读由文件当前位置等因素决定。
    fn read(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 向 `fd` 写入 `buf`（Linux `write`）。
    ///
    /// 按惯例返回实际写入的字节数，出错返回负错误码；写入多少、是否成功由
    /// 实现层决定。
    fn write(fd: usize, buf: &[u8]) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取已打开文件 `fd` 的状态（Linux `stat`）。
    ///
    /// 读取文件元数据（大小、权限、类型等）。按惯例需要一个用于写回结果的
    /// `stat` 结构体指针，当前签名尚未携带该参数，属接口形状占位。
    fn stat(fd: usize) -> SyscallResult<i32> {
        Err(PosixErrno::ENOSYS)
    }

    /// 通过路径 `path` 获取文件状态（Linux `stat` / `lstat`）。
    ///
    /// 按路径名定位文件并读取其元数据（大小、权限、类型等），按惯例将结果写入
    /// 传入的 `stat` 结构体（当前签名尚未携带该参数）；路径不存在时按惯例返回
    /// `ENOENT` 类错误码。
    fn file_stat(path: &str) -> SyscallResult<i32> {
        Err(PosixErrno::ENOSYS)
    }

    /// 创建新任务（细粒度资源控制，类似 Linux `clone`）。
    ///
    /// - `flags`：逐项控制虚拟地址空间、文件描述符表、线程组与内核栈是共享还是隔离；
    /// - `user_sp`：子任务初始用户栈指针；为 `0` 时沿用父任务当前 `sp`；
    /// - `entry`：子任务入口地址；为 `0` 时从 `fork` 调用点之后继续执行且子任务收到返回值 `0`；
    /// - `arg`：`entry != 0` 时通过 `a0` 传给子任务入口的参数。
    ///
    /// 父任务收到新任务 tid，出错返回负错误码。
    fn fork(flags: ForkFlags, user_sp: usize, entry: usize, arg: usize) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 在 [`fork`](Self::fork) 之上封装：新建独立进程（COW 地址空间、独立 fd 表、新 tgid）。
    ///
    /// 父进程返回子进程 tid，子进程返回 `0`。
    fn spawn_process() -> SyscallResult<usize> {
        Self::fork(ForkFlags::process(), 0, 0, 0)
    }

    /// 在 [`fork`](Self::fork) 之上封装：在当前进程内新建线程（共享地址空间、fd 表与 tgid）。
    ///
    /// 线程从 `entry(arg)` 启动，使用 `user_sp` 作为用户栈顶；成功返回新线程 tid。
    fn spawn_thread(entry: usize, user_sp: usize, arg: usize) -> SyscallResult<usize> {
        Self::fork(ForkFlags::thread(), user_sp, entry, arg)
    }

    /// 用新程序替换当前进程映像（Linux `execve`）。
    ///
    /// 加载 `path` 指向的可执行文件，以 `args` 作为 argv、`env` 作为结构化环境变量键值对
    /// 启动；成功后不返回（进程映像已被替换），失败返回负错误码。
    fn execve(path: &str, args: &[&str], env: &[(&str, &str)]) -> SyscallResult<i32> {
        Err(PosixErrno::ENOSYS)
    }

    /// 将匿名内存或打开文件映射到当前进程虚拟地址空间（Linux `mmap`）。
    ///
    /// - `addr`：`None` 时由内核自动选择页对齐虚拟地址；`Some(va)` 为提示地址或固定地址（配合
    ///   [`MemoryMapFlags::fixed`] / [`MemoryMapFlags::fixed_no_replace`]）。
    /// - `len`：映射字节长度（须大于 0，内核按页向上对齐）。
    /// - `prot`：页访问权限（[`MemoryProtection`]）。
    /// - `flags`：映射共享性、匿名性与固定地址标志（[`MemoryMapFlags`]）。
    /// - `fd`：文件映射时为已打开文件描述符，匿名映射时为 `None`。
    /// - `offset`：文件内起始偏移（须按页对齐；匿名映射时须为 0）。
    ///
    /// 成功返回映射起始虚拟地址，失败返回负错误码。
    fn memory_map(
        addr: Option<usize>,
        len: usize,
        prot: MemoryProtection,
        flags: MemoryMapFlags,
        fd: Option<Fd>,
        offset: usize,
    ) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 解除当前进程虚拟地址区间 `[addr, addr + len)` 的内存映射（Linux `munmap`）。
    ///
    /// `addr` 须页对齐，`len` 须大于 0；若涉及共享文件映射会先回写脏数据，
    /// 若涉及共享内存段会同步递减附着计数。
    fn memory_unmap(addr: usize, len: usize) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 修改当前进程虚拟地址区间 `[addr, addr + len)` 的访问权限（Linux `mprotect`）。
    ///
    /// `addr` 须页对齐；区间内存在未映射空洞时返回 `ENOMEM`。
    fn memory_protect(addr: usize, len: usize, prot: MemoryProtection) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 将当前进程虚拟地址区间 `[addr, addr + len)` 中的共享文件映射回写到底层文件（Linux `msync`）。
    fn memory_sync(addr: usize, len: usize, flags: MemorySyncFlags) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 读取目录 `fd` 的下一个目录项名称到 `buf`，返回写入字节数；目录末尾返回 `0`。
    fn read_dir(fd: usize, buf: &mut [u8]) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 终止当前任务（状态码 `code`）。
    fn exit(code: i32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 等待并回收目标任务 `tid`（`0` 表示任意子任务）；子任务仍在运行时阻塞直到其退出。
    fn wait(tid: usize) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 按 Linux `waitpid(2)` 语义等待子进程退出。
    ///
    /// - `target`：指定等待任意子进程、特定子进程、当前进程组或指定进程组；
    /// - `options`：控制非阻塞（`no_hang` / `WNOHANG`）与仅查看不回收（`no_wait` / `WNOWAIT`）等行为；
    /// - 返回 `Ok(Some((tid, status)))` 表示已等到目标子进程退出；
    /// - 返回 `Ok(None)` 表示置位 `no_hang` 且尚无已退出子进程；
    /// - 无匹配子进程时返回 `ECHILD`。
    fn wait_pid(
        target: WaitTarget,
        options: WaitOptions,
    ) -> SyscallResult<Option<(usize, WaitStatus)>> {
        Err(PosixErrno::ENOSYS)
    }

    /// 使当前任务阻塞休眠至少 `duration`（类似 Linux `nanosleep` / `sleep`）。
    ///
    /// 休眠期间任务处于 `Blocking` 状态不占用 CPU；`duration` 为零时主动让出一次调度机会。
    fn sleep(duration: core::time::Duration) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 主动让出当前 CPU 时间片。
    fn yield_now() -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 关机与重启
    /// 只有当`magic1`等于`0xfee1dead`且`magic2`等于`0x00114514`时`reboot`才会被执行
    fn reboot(magic1: u32, magic2: u32, command: RebootCommand) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取当前进程的真实用户 ID（Linux `getuid`）。
    fn uid() -> SyscallResult<u32> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取当前进程的有效用户 ID（Linux `geteuid`）。
    fn effective_uid() -> SyscallResult<u32> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取当前进程的真实组 ID（Linux `getgid`）。
    fn gid() -> SyscallResult<u32> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取当前进程的有效组 ID（Linux `getegid`）。
    fn effective_gid() -> SyscallResult<u32> {
        Err(PosixErrno::ENOSYS)
    }

    /// 设置用户 ID（Linux `setuid`）。
    ///
    /// - 特权进程（`effective_uid == 0`）：同时将 `real_uid`、`effective_uid`、`saved_uid` 设为 `uid`；
    /// - 非特权进程：仅当 `uid` 等于当前 `real_uid`、`effective_uid` 或 `saved_uid` 时将 `effective_uid` 设为 `uid`，否则返回 `EPERM`。
    fn set_uid(uid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 设置有效用户 ID（POSIX `seteuid`）。
    ///
    /// - 特权进程（`effective_uid == 0`）：可将 `effective_uid` 设为任意值；
    /// - 非特权进程：仅当 `effective_uid` 等于当前 `real_uid`、`effective_uid` 或 `saved_uid` 时允许，否则返回 `EPERM`。
    fn set_effective_uid(effective_uid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 设置组 ID（Linux `setgid`）。
    ///
    /// - 特权进程（`effective_uid == 0`）：同时将 `real_gid`、`effective_gid`、`saved_gid` 设为 `gid`；
    /// - 非特权进程：仅当 `gid` 等于当前 `real_gid`、`effective_gid` 或 `saved_gid` 时将 `effective_gid` 设为 `gid`，否则返回 `EPERM`。
    fn set_gid(gid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 设置有效组 ID（POSIX `setegid`）。
    ///
    /// - 特权进程（`effective_uid == 0`）：可将 `effective_gid` 设为任意值；
    /// - 非特权进程：仅当 `effective_gid` 等于当前 `real_gid`、`effective_gid` 或 `saved_gid` 时允许，否则返回 `EPERM`。
    fn set_effective_gid(effective_gid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 设置真实与有效用户 ID（POSIX `setreuid`）。
    ///
    /// 参数为 [`ID_UNCHANGED`]（`u32::MAX`）表示保持对应字段不变。
    fn set_re_uid(real_uid: u32, effective_uid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 设置真实与有效组 ID（POSIX `setregid`）。
    ///
    /// 参数为 [`ID_UNCHANGED`]（`u32::MAX`）表示保持对应字段不变。
    fn set_re_gid(real_gid: u32, effective_gid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 同时设置真实、有效与保存设置用户 ID（Linux `setresuid`）。
    ///
    /// 参数为 [`ID_UNCHANGED`]（`u32::MAX`）表示保持对应字段不变。
    fn set_res_uid(real_uid: u32, effective_uid: u32, saved_uid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 同时设置真实、有效与保存设置组 ID（Linux `setresgid`）。
    ///
    /// 参数为 [`ID_UNCHANGED`]（`u32::MAX`）表示保持对应字段不变。
    fn set_res_gid(real_gid: u32, effective_gid: u32, saved_gid: u32) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取当前进程的 `(real_uid, effective_uid, saved_uid)`（Linux `getresuid`）。
    fn res_uid() -> SyscallResult<(u32, u32, u32)> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取当前进程的 `(real_gid, effective_gid, saved_gid)`（Linux `getresgid`）。
    fn res_gid() -> SyscallResult<(u32, u32, u32)> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取或创建 System V 消息队列（Linux `msgget`）。
    ///
    /// - `key` 为 [`IPC_PRIVATE`] 时总是创建新的私有消息队列；
    /// - 成功返回消息队列标识符（`queue_id`），失败返回负错误码。
    fn message_queue_get(key: usize, flags: IpcFlags) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 向消息队列 `queue_id` 发送一条消息（Linux `msgsnd`）。
    ///
    /// `message_type` 必须严格大于 0，`payload` 为消息负载字节切片。
    fn message_queue_send(
        queue_id: usize,
        message_type: i64,
        payload: &[u8],
        flags: MessageFlags,
    ) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 从消息队列 `queue_id` 接收一条消息到 `buf`（Linux `msgrcv`）。
    ///
    /// 成功返回 `(实际消息类型, 写入 buf 的负载字节数)`。
    fn message_queue_recv(
        queue_id: usize,
        buf: &mut [u8],
        message_type: i64,
        flags: MessageFlags,
    ) -> SyscallResult<(i64, usize)> {
        Err(PosixErrno::ENOSYS)
    }

    /// 对消息队列 `queue_id` 执行控制操作（Linux `msgctl`）。
    ///
    /// - [`IpcControlCommand::STAT`]：将队列元数据写入 `buf`；
    /// - [`IpcControlCommand::SET`]：按 `buf` 更新属主、权限与容量上限；
    /// - [`IpcControlCommand::REMOVE_ID`]：删除消息队列（忽略 `buf`）。
    fn message_queue_ctl(
        queue_id: usize,
        command: IpcControlCommand,
        buf: Option<&mut MessageQueueStat>,
    ) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 获取或创建 System V 共享内存段（Linux `shmget`）。
    ///
    /// - `key` 为 [`IPC_PRIVATE`] 时总是创建新的私有共享内存段；
    /// - `size` 为段字节大小（打开已有段时可为 `0` 表示沿用原大小）；
    /// - 成功返回共享内存段标识符（`shm_id`），失败返回负错误码。
    fn shared_memory_get(key: usize, size: usize, flags: IpcFlags) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 将 System V 共享内存段 `shm_id` 附着到当前进程地址空间（Linux `shmat`）。
    ///
    /// - `addr` 为 `None` 时由内核自动选择映射起始地址；
    /// - `flags` 控制只读（`read_only`）、向下对齐（`round_down`）、覆盖映射（`remap`）
    ///   与可执行权限（`exec`）；
    /// - 成功返回映射起始虚拟地址，失败返回负错误码。
    fn shared_memory_attach(
        shm_id: usize,
        addr: Option<usize>,
        flags: SharedMemoryAttachFlags,
    ) -> SyscallResult<usize> {
        Err(PosixErrno::ENOSYS)
    }

    /// 将起始虚拟地址为 `addr` 的共享内存段从当前进程地址空间分离（Linux `shmdt`）。
    fn shared_memory_detach(addr: usize) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 对共享内存段 `shm_id` 执行控制操作（Linux `shmctl`）。
    ///
    /// - [`IpcControlCommand::STAT`]：将段元数据写入 `buf`；
    /// - [`IpcControlCommand::SET`]：按 `buf` 更新属主与权限位；
    /// - [`IpcControlCommand::REMOVE_ID`]：标记删除共享内存段（所有附着分离后回收）。
    fn shared_memory_ctl(
        shm_id: usize,
        command: IpcControlCommand,
        buf: Option<&mut SharedMemoryStat>,
    ) -> SyscallResult<()> {
        Err(PosixErrno::ENOSYS)
    }

    /// 创建一对匿名管道文件描述符 `(read_fd, write_fd)`（Linux `pipe` / `pipe2`）。
    ///
    /// `flags` 支持 `O_NONBLOCK` 等打开标志（为 `0` 时等价于 `pipe(2)`）。
    fn pipe(flags: u32) -> SyscallResult<(Fd, Fd)> {
        Err(PosixErrno::ENOSYS)
    }
}

/// System V IPC 私有键（对应 Linux `<linux/ipc.h>` 的 `IPC_PRIVATE = 0`）。
///
/// 传入该键时，总是创建一个新的私有 IPC 对象，不加入全局键映射表。
pub const IPC_PRIVATE: usize = 0;

// System V IPC 通用标志位，布局与 Linux `<linux/ipc.h>` 一致：
//
// ```text
// 11          10        9         8 7 6   5 4 3   2 1 0
// IPC_NOWAIT  IPC_EXCL  IPC_CREAT 属主    属组    其他
// 0o04000     0o02000   0o01000   rwx     rwx     rwx
// ```
//
// 注：bit 12 及以上由各子系统自行定义（如 `MSG_NOERROR` / `MSG_EXCEPT` / `MSG_COPY`、
// `SHM_NORESERVE`、`SEM_UNDO` 等），不属于通用 IPC 标志位。
bits! {
    pub type IpcFlags : u32 {
        // 通用资源获取 / 操作标志位（`IPC_NOWAIT` / `IPC_EXCL` / `IPC_CREAT`）。
        no_wait: 11,
        exclusive: 10,
        create: 9,

        // 低 9 位 POSIX 权限模式（`0o777`）。
        mode: 0 => 8,

        // 属主（owner）rwx 权限位（注：System V IPC 忽略执行位，但保留完整布局）。
        user_read: 8,
        user_write: 7,
        user_execute: 6,
        user: 6 => 8,

        // 属组（group）rwx 权限位。
        group_read: 5,
        group_write: 4,
        group_execute: 3,
        group: 3 => 5,

        // 其他用户（other）rwx 权限位。
        other_read: 2,
        other_write: 1,
        other_execute: 0,
        other: 0 => 2,
    }
}

// System V 消息队列收发标志位，布局与 Linux `<linux/msg.h>` 一致：
//
// ```text
// 14        13          12           11          10..0
// MSG_COPY  MSG_EXCEPT  MSG_NOERROR  IPC_NOWAIT  IpcFlags 低位
// 0o40000   0o20000     0o10000      0o04000
// ```
bits! {
    pub type MessageFlags : u32 {
        // Linux `MSG_COPY`（`0o40000`）：非破坏性复制第 `message_type` 条消息
        // （须与 `IPC_NOWAIT` 同用，且与 `MSG_EXCEPT` 互斥）。
        copy: 14,
        // Linux `MSG_EXCEPT`（`0o20000`）：当 `message_type > 0` 时接收第一条类型不等于 `message_type` 的消息。
        except: 13,
        // Linux `MSG_NOERROR`（`0o10000`）：消息体长度超过接收上限时截断而不返回 `E2BIG`。
        no_error: 12,
        // 通用 IPC 标志位（低 12 位：`IPC_NOWAIT` / `IPC_EXCL` / `IPC_CREAT` / `mode`）。
        ipc: IpcFlags : 0 => 11,
        // 快捷访问 `IPC_NOWAIT`（bit 11）。
        no_wait: 11,
    }
}

impl From<IpcFlags> for MessageFlags {
    #[inline]
    fn from(flags: IpcFlags) -> Self {
        Self::from(u32::from(flags))
    }
}

/// System V IPC 通用控制命令（对应 Linux `IPC_RMID` / `IPC_SET` / `IPC_STAT`）。
numeric! {
    pub enum IpcControlCommand : u32 {
        REMOVE_ID = 0,
        SET = 1,
        STAT = 2,
    }
}

/// System V IPC 对象通用权限与所有权描述（对应 Linux `struct ipc_perm`）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct IpcPermissions {
    /// 关联的 IPC 键（私有对象为 [`IPC_PRIVATE`]）。
    pub key: usize,
    /// 当前属主 UID。
    pub uid: u32,
    /// 当前属组 GID。
    pub gid: u32,
    /// 创建者 UID。
    pub creator_uid: u32,
    /// 创建者 GID。
    pub creator_gid: u32,
    /// 低 9 位 POSIX 权限位（`0o777`）。
    pub mode: u16,
}

/// System V 消息队列元数据与统计信息（对应 Linux `struct msqid_ds`）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MessageQueueStat {
    /// 所有权与权限位（`ipc_perm`）。
    pub permissions: IpcPermissions,
    /// 最近一次成功发送的时间戳（`msg_stime`）。
    pub last_send_time: u64,
    /// 最近一次成功接收的时间戳（`msg_rtime`）。
    pub last_recv_time: u64,
    /// 队列创建或最近一次 `SET` 的时间戳（`msg_ctime`）。
    pub change_time: u64,
    /// 当前队列中已占用的总字节数（`msg_cbytes`）。
    pub current_bytes: usize,
    /// 当前队列中的消息条数（`msg_qnum`）。
    pub message_count: usize,
    /// 队列允许容纳的最大总字节数（`msg_qbytes`）。
    pub max_bytes: usize,
    /// 最近一次成功发送的进程 ID（`msg_lspid`）。
    pub last_send_pid: usize,
    /// 最近一次成功接收的进程 ID（`msg_lrpid`）。
    pub last_recv_pid: usize,
}

// System V 共享内存附着标志位，布局与 Linux `<linux/shm.h>` 一致：
//
// ```text
// 15        14         13       12
// SHM_EXEC  SHM_REMAP  SHM_RND  SHM_RDONLY
// 0o100000  0o40000    0o20000  0o10000
// ```
bits! {
    pub type SharedMemoryAttachFlags : u32 {
        // Linux `SHM_RDONLY`（`0o10000`）：以只读方式附着。
        read_only: 12,
        // Linux `SHM_RND`（`0o20000`）：将指定 `addr` 向下对齐到页边界（`SHMLBA`）。
        round_down: 13,
        // Linux `SHM_REMAP`（`0o40000`）：替换目标地址区间上已有的映射（要求 `addr` 非空）。
        remap: 14,
        // Linux `SHM_EXEC`（`0o100000`）：允许附着区域执行代码。
        exec: 15,
    }
}

/// System V 共享内存段元数据与统计信息（对应 Linux `struct shmid_ds`）。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct SharedMemoryStat {
    /// 所有权与权限位（`shm_perm`）。
    pub permissions: IpcPermissions,
    /// 共享内存段字节大小（`shm_segsz`）。
    pub segment_size: usize,
    /// 最近一次成功 `shmat` 的时间戳（`shm_atime`）。
    pub last_attach_time: u64,
    /// 最近一次成功 `shmdt` 的时间戳（`shm_dtime`）。
    pub last_detach_time: u64,
    /// 段创建或最近一次 `IPC_SET` 的时间戳（`shm_ctime`）。
    pub change_time: u64,
    /// 创建该段的进程 ID（`shm_cpid`）。
    pub creator_pid: usize,
    /// 最近一次 `shmat` / `shmdt` 的进程 ID（`shm_lpid`）。
    pub last_op_pid: usize,
    /// 当前附着（映射）计数（`shm_nattch`）。
    pub attach_count: usize,
}

/// 匿名映射在底层寄存器 ABI 中表示「无文件描述符」的哨兵值（对应 POSIX `fd = -1`）。
pub const MMAP_NO_FD: usize = usize::MAX;

// 内存映射访问权限位，布局与 Linux `PROT_*` 一致：
// - `read` (bit 0) = `PROT_READ` (`0x1`)
// - `write` (bit 1) = `PROT_WRITE` (`0x2`)
// - `execute` (bit 2) = `PROT_EXEC` (`0x4`)
// 全零表示 `PROT_NONE`。
bits! {
    pub type MemoryProtection : u32 {
        read: 0,
        write: 1,
        execute: 2,
    }
}

impl MemoryProtection {
    /// 不可访问（`PROT_NONE`）。
    pub const fn none() -> Self {
        Self::new()
    }

    /// 只读（`PROT_READ`）。
    pub const fn read_only() -> Self {
        Self::from(0x1)
    }

    /// 读写（`PROT_READ | PROT_WRITE`）。
    pub const fn read_write() -> Self {
        Self::from(0x3)
    }

    /// 读执行（`PROT_READ | PROT_EXEC`）。
    pub const fn read_exec() -> Self {
        Self::from(0x5)
    }
}

// 内存映射标志位，布局与 Linux `MAP_*` 一致：
// - `shared` (bit 0) = `MAP_SHARED` (`0x01`)
// - `private` (bit 1) = `MAP_PRIVATE` (`0x02`)
// - `fixed` (bit 4) = `MAP_FIXED` (`0x10`)
// - `anonymous` (bit 5) = `MAP_ANONYMOUS` (`0x20`)
// - `fixed_no_replace` (bit 20) = `MAP_FIXED_NOREPLACE` (`0x100000`)
bits! {
    pub type MemoryMapFlags : u32 {
        shared: 0,
        private: 1,
        fixed: 4,
        anonymous: 5,
        fixed_no_replace: 20,
    }
}

impl MemoryMapFlags {
    /// 私有匿名映射（`MAP_PRIVATE | MAP_ANONYMOUS`）。
    pub const fn private_anonymous() -> Self {
        Self::from(0x22)
    }

    /// 共享匿名映射（`MAP_SHARED | MAP_ANONYMOUS`）。
    pub const fn shared_anonymous() -> Self {
        Self::from(0x21)
    }

    /// 私有文件映射（`MAP_PRIVATE`）。
    pub const fn private_file() -> Self {
        Self::from(0x02)
    }

    /// 共享文件映射（`MAP_SHARED`）。
    pub const fn shared_file() -> Self {
        Self::from(0x01)
    }
}

// 内存同步标志位，布局与 Linux `MS_*` 一致：
// - `async_sync` (bit 0) = `MS_ASYNC` (`0x1`)
// - `invalidate` (bit 1) = `MS_INVALIDATE` (`0x2`)
// - `sync` (bit 2) = `MS_SYNC` (`0x4`)
bits! {
    pub type MemorySyncFlags : u32 {
        async_sync: 0,
        invalidate: 1,
        sync: 2,
    }
}

/// 在 `set_re_uid` / `set_re_gid` / `set_res_uid` / `set_res_gid` 中表示「不修改该 ID 字段」的哨兵值
/// （对应 POSIX `(uid_t)-1` / `(gid_t)-1`）。
pub const ID_UNCHANGED: u32 = u32::MAX;

/// `wait_pid` 的目标子进程选择器（对应 Linux `waitpid(2)` 的 `pid` 参数语义）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitTarget {
    /// 等待任意子进程（对应 Linux `pid == -1`）。
    Any,
    /// 等待指定任务/进程 ID（对应 Linux `pid > 0`）。
    Task(usize),
    /// 等待与调用者同进程组的任意子进程（对应 Linux `pid == 0`）。
    CurrentProcessGroup,
    /// 等待指定进程组的任意子进程（对应 Linux `pid < -1`，值为 `|pid|`）。
    ProcessGroup(usize),
}

impl WaitTarget {
    /// 编码为与 Linux `waitpid(2)` 一致的有符号 `i64` 参数，用于寄存器传递。
    #[inline]
    pub const fn to_raw(self) -> i64 {
        match self {
            Self::Any => -1,
            Self::CurrentProcessGroup => 0,
            Self::Task(id) => id as i64,
            Self::ProcessGroup(pgid) => -(pgid as i64),
        }
    }

    /// 从 Linux `waitpid(2)` 风格的有符号 `i64` 解码为 [`WaitTarget`]。
    #[inline]
    pub const fn from_raw(raw: i64) -> Self {
        if raw == -1 {
            Self::Any
        } else if raw == 0 {
            Self::CurrentProcessGroup
        } else if raw > 0 {
            Self::Task(raw as usize)
        } else {
            Self::ProcessGroup(raw.unsigned_abs() as usize)
        }
    }
}

// `wait_pid` 选项标志位，布局与 Linux `<sys/wait.h>` 一致：
// - `no_hang` (bit 0) = `WNOHANG` (`0x1`)
// - `untraced` (bit 1) = `WUNTRACED` (`0x2`)
// - `continued` (bit 3) = `WCONTINUED` (`0x8`)
// - `no_wait` (bit 24) = `WNOWAIT` (`0x0100_0000`)
bits! {
    pub type WaitOptions : u32 {
        no_hang: 0,
        untraced: 1,
        continued: 3,
        no_wait: 24,
    }
}

/// 子进程退出状态编码（对应 POSIX `wstatus`）。
///
/// 正常退出时高字节保存退出码低 8 位：`((code & 0xff) << 8)`，低 7 位为 0。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitStatus(pub i32);

impl WaitStatus {
    /// 构造正常退出的状态值（`WIFEXITED` 为真，`WEXITSTATUS == code & 0xff`）。
    #[inline]
    pub const fn exited(code: i32) -> Self {
        Self((code & 0xff) << 8)
    }

    /// 返回底层 POSIX `wstatus` 原始整数。
    #[inline]
    pub const fn raw(self) -> i32 {
        self.0
    }

    /// 判断子进程是否正常退出（对应 `WIFEXITED`）。
    #[inline]
    pub const fn is_exited(self) -> bool {
        (self.0 & 0x7f) == 0
    }

    /// 若正常退出则返回退出码（对应 `WEXITSTATUS`）。
    #[inline]
    pub const fn exit_code(self) -> Option<i32> {
        if self.is_exited() {
            Some((self.0 >> 8) & 0xff)
        } else {
            None
        }
    }
}

numeric! {
    pub enum RebootCommand: u32 {
        SHUTDOWN = 0x67676767,
        COLD_REBOOT = 0x91781313,
        WARM_REBOOT = 0x1919810A,
    }
}

pub const REBOOT_MAGIC1: u32 = 0xFEE1DEAD;
pub const REBOOT_MAGIC2: u32 = 0x00114514;

numeric! {
    pub enum Syscall : u64 {
        OPEN = 0,
        CLOSE = 1,
        READ = 2,
        WRITE = 3,
        STAT = 4,
        FILE_STAT = 5,
        FORK = 6,
        EXECVE = 7,
        SPAWN_PROCESS = 8,
        SPAWN_THREAD = 9,
        READ_DIR = 10,
        EXIT = 11,
        WAIT = 12,
        YIELD = 13,
        REBOOT = 14,
        GET_UID = 15,
        GET_EUID = 16,
        GET_GID = 17,
        GET_EGID = 18,
        SET_UID = 19,
        SET_EUID = 20,
        SET_GID = 21,
        SET_EGID = 22,
        SET_RE_UID = 23,
        SET_RE_GID = 24,
        SET_RES_UID = 25,
        SET_RES_GID = 26,
        GET_RES_UID = 27,
        GET_RES_GID = 28,
        MSG_GET = 29,
        MSG_SEND = 30,
        MSG_RECV = 31,
        MSG_CTL = 32,
        MMAP = 33,
        MUNMAP = 34,
        MPROTECT = 35,
        MSYNC = 36,
        SHM_GET = 37,
        SHM_ATTACH = 38,
        SHM_DETACH = 39,
        SHM_CTL = 40,
        PIPE = 41,
        WAIT_PID = 42,
        SLEEP = 43,
    }
}
