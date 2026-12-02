#![no_std]
#![no_main]

use goethite_userland::{
    IpcFlags, IpcControlCommand, MessageFlags, MessageQueueStat, PosixErrno, SyscallOps, Syscalls, args, eprintln, exit,
    println,
};

const DEFAULT_KEY: usize = 0x1234;
const DEFAULT_TYPE: i64 = 0;

fn usage() {
    println!("usage: msgrecv [key] [msgtyp] [--wait] [--except] [--copy] [--rm]");
    println!("  default: key=0x1234 msgtyp=0 (FIFO, non-blocking)");
}

fn parse_usize(s: &str) -> Option<usize> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        usize::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<usize>().ok()
    }
}

#[unsafe(no_mangle)]
pub fn main() {
    let mut key = DEFAULT_KEY;
    let mut msgtyp = DEFAULT_TYPE;
    let mut wait = false;
    let mut except = false;
    let mut copy = false;
    let mut remove = false;
    let mut pos = 0usize;

    if let Some(iter) = args() {
        for arg in iter.skip(1) {
            match arg {
                "-h" | "--help" => {
                    usage();
                    exit(0);
                }
                "--wait" | "-w" => wait = true,
                "--except" | "-e" => except = true,
                "--copy" | "-c" => copy = true,
                "--rm" | "-r" => remove = true,
                _ => {
                    if pos == 0 {
                        key = match parse_usize(arg) {
                            Some(k) => k,
                            None => {
                                eprintln!("msgrecv: invalid key '{}'", arg);
                                usage();
                                exit(2);
                            }
                        };
                    } else if pos == 1 {
                        msgtyp = match arg.parse::<i64>() {
                            Ok(t) => t,
                            Err(_) => {
                                eprintln!("msgrecv: invalid msgtyp '{}'", arg);
                                usage();
                                exit(2);
                            }
                        };
                    } else {
                        eprintln!("msgrecv: unexpected argument '{}'", arg);
                        usage();
                        exit(2);
                    }
                    pos += 1;
                }
            }
        }
    }

    let msqid = match Syscalls::message_queue_get(key, IpcFlags::new()) {
        Ok(id) => id,
        Err(err) => {
            eprintln!("msgrecv: msgget(key={:#x}) failed: {:?}", key, err);
            exit(1);
        }
    };

    let flags = MessageFlags::builder()
        .set_no_wait(!wait || copy)
        .set_except(except)
        .set_copy(copy)
        .build();

    let mut buf = [0u8; 1024];
    let (recv_type, len) = loop {
        match Syscalls::message_queue_recv(msqid, &mut buf, msgtyp, flags) {
            Ok(res) => break res,
            Err(PosixErrno::EAGAIN) if wait && !copy => {
                let _ = Syscalls::yield_now();
            }
            Err(err) => {
                eprintln!(
                    "msgrecv: msgrcv(msqid={}, msgtyp={}) failed: {:?}",
                    msqid, msgtyp, err
                );
                exit(1);
            }
        }
    };

    match core::str::from_utf8(&buf[..len]) {
        Ok(text) => println!(
            "msgrecv: received from key={:#x} msqid={} type={} len={} payload=\"{}\"",
            key, msqid, recv_type, len, text
        ),
        Err(_) => println!(
            "msgrecv: received from key={:#x} msqid={} type={} len={} (binary)",
            key, msqid, recv_type, len
        ),
    }

    let mut ds = MessageQueueStat::default();
    match Syscalls::message_queue_ctl(msqid, IpcControlCommand::STAT, Some(&mut ds)) {
        Ok(()) => println!(
            "msgrecv: stat qnum={} cbytes={}/{} lrpid={}",
            ds.message_count, ds.current_bytes, ds.max_bytes, ds.last_recv_pid
        ),
        Err(err) => eprintln!("msgrecv: msgctl(STAT) failed: {:?}", err),
    }

    if remove {
        match Syscalls::message_queue_ctl(msqid, IpcControlCommand::REMOVE_ID, None) {
            Ok(()) => println!("msgrecv: removed msqid={}", msqid),
            Err(err) => {
                eprintln!("msgrecv: msgctl(RMID) failed: {:?}", err);
                exit(1);
            }
        }
    }
}
