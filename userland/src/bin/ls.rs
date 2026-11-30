#![no_std]
#![no_main]

use core::str;

use goethite_userland::{
    SyscallOps, Syscalls,
    alloc::{string::String, vec::Vec},
    args, env, eprintln, exit, println,
};

fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(seg),
        }
    }

    if parts.is_empty() {
        return String::from("/");
    }

    let mut out = String::new();
    for part in parts {
        out.push('/');
        out.push_str(part);
    }
    out
}

fn current_dir() -> String {
    match env::get("PWD") {
        Some(pwd) if !pwd.is_empty() => normalize_path(&pwd),
        _ => String::from("/"),
    }
}

fn home_dir() -> String {
    match env::get("HOME") {
        Some(home) if !home.is_empty() => normalize_path(&home),
        _ => String::from("/"),
    }
}

fn resolve_path(raw: &str) -> String {
    if raw == "~" {
        return home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        let mut full = home_dir();
        full.push('/');
        full.push_str(rest);
        return normalize_path(&full);
    }
    if raw.starts_with('/') {
        return normalize_path(raw);
    }
    let mut full = current_dir();
    full.push('/');
    full.push_str(raw);
    normalize_path(&full)
}

fn list_dir(path: &str) {
    let fd = match Syscalls::open(path, 0, 0) {
        Ok(fd) => fd,
        Err(err) => {
            eprintln!("ls: cannot open '{}': {:?}", path, err);
            exit(1);
        }
    };

    let mut name_buf = [0u8; 64];
    loop {
        match Syscalls::read_dir(fd, &mut name_buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Ok(name) = str::from_utf8(&name_buf[..n]) {
                    println!("{}", name);
                }
            }
            Err(err) => {
                eprintln!("ls: read_dir '{}': {:?}", path, err);
                let _ = Syscalls::close(fd);
                exit(1);
            }
        }
    }

    let _ = Syscalls::close(fd);
}

#[unsafe(no_mangle)]
pub fn main() {
    let mut had_arg = false;
    if let Some(iter) = args() {
        for path in iter.skip(1) {
            had_arg = true;
            let resolved = resolve_path(path);
            list_dir(&resolved);
        }
    }
    if !had_arg {
        let pwd = current_dir();
        list_dir(&pwd);
    }
}
