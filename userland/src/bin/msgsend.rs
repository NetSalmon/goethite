#![no_std]
#![no_main]

use goethite_userland::{
    IpcControlCommand, IpcFlags, MessageFlags, MessageQueueStat, SyscallOps, Syscalls,
    alloc::string::String, args, eprintln, exit, println,
};

const DEFAULT_KEY: usize = 0x1234;
const DEFAULT_TYPE: i64 = 1;
const DEFAULT_MESSAGE: &str = "hello from msgsend";

fn usage() {
    println!("usage: msgsend [key] [type] [message...]");
    println!("  default: key=0x1234 type=1 message=\"hello from msgsend\"");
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
    let mut payload = String::new();

    if let Some(mut iter) = args() {
        let _prog = iter.next();
        if let Some(first) = iter.next() {
            if first == "-h" || first == "--help" {
                usage();
                exit(0);
            }
            key = match parse_usize(first) {
                Some(k) => k,
                None => {
                    eprintln!("msgsend: invalid key '{}'", first);
                    usage();
                    exit(2);
                }
            };
        }
        if let Some(second) = iter.next() {
            msgtyp = match second.parse::<i64>() {
                Ok(t) => t,
                Err(_) => {
                    eprintln!("msgsend: invalid type '{}'", second);
                    usage();
                    exit(2);
                }
            };
        }
        for part in iter {
            if !payload.is_empty() {
                payload.push(' ');
            }
            payload.push_str(part);
        }
    }

    let text = if payload.is_empty() {
        DEFAULT_MESSAGE
    } else {
        payload.as_str()
    };

    let flags = IpcFlags::builder().set_create(true).set_mode(0o666).build();
    let msqid = match Syscalls::message_queue_get(key, flags) {
        Ok(id) => id,
        Err(err) => {
            eprintln!("msgsend: msgget(key={:#x}) failed: {:?}", key, err);
            exit(1);
        }
    };

    if let Err(err) =
        Syscalls::message_queue_send(msqid, msgtyp, text.as_bytes(), MessageFlags::new())
    {
        eprintln!(
            "msgsend: msgsnd(msqid={}, type={}) failed: {:?}",
            msqid, msgtyp, err
        );
        exit(1);
    }

    println!(
        "msgsend: sent to key={:#x} msqid={} type={} len={} payload=\"{}\"",
        key,
        msqid,
        msgtyp,
        text.len(),
        text
    );

    let mut ds = MessageQueueStat::default();
    match Syscalls::message_queue_ctl(msqid, IpcControlCommand::STAT, Some(&mut ds)) {
        Ok(()) => println!(
            "msgsend: stat qnum={} cbytes={}/{} lspid={}",
            ds.message_count, ds.current_bytes, ds.max_bytes, ds.last_send_pid
        ),
        Err(err) => eprintln!("msgsend: msgctl(STAT) failed: {:?}", err),
    }
}
