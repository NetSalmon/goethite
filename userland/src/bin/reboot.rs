#![no_std]
#![no_main]

use goethite_userland::{
    REBOOT_MAGIC1, REBOOT_MAGIC2, RebootCommand, SyscallOps, Syscalls, args, eprintln, exit,
    println,
};

fn usage() {
    println!("usage: reboot [-c|--cold | -w|--warm | -p|--poweroff|-s|--shutdown]");
}

#[unsafe(no_mangle)]
pub fn main() {
    let mut cmd = RebootCommand::COLD_REBOOT;

    if let Some(iter) = args() {
        for arg in iter.skip(1) {
            match arg {
                "-c" | "--cold" => cmd = RebootCommand::COLD_REBOOT,
                "-w" | "--warm" => cmd = RebootCommand::WARM_REBOOT,
                "-p" | "--poweroff" | "-s" | "--shutdown" => cmd = RebootCommand::SHUTDOWN,
                "-h" | "--help" => {
                    usage();
                    exit(0);
                }
                _ => {
                    eprintln!("reboot: unknown option '{}'", arg);
                    usage();
                    exit(2);
                }
            }
        }
    }

    if let Err(err) = Syscalls::reboot(REBOOT_MAGIC1, REBOOT_MAGIC2, cmd) {
        eprintln!("reboot: syscall failed: {:?}", err);
        exit(1);
    }
}
