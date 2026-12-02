#![no_std]
#![no_main]

use goethite_userland::{
    PosixErrno, STDIN, STDOUT, SyscallOps, Syscalls,
    alloc::{format, string::String, vec::Vec},
    env, eprintln, exit, print, println,
};

fn read_line() -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];

    loop {
        match Syscalls::read(STDIN, &mut byte) {
            Ok(0) => {
                let _ = Syscalls::yield_now();
            }
            Ok(_) => {
                let ch = byte[0];
                match ch {
                    b'\r' | b'\n' => {
                        let _ = Syscalls::write(STDOUT, b"\n");
                        break;
                    }
                    0x08 | 0x7f => {
                        if buf.pop().is_some() {
                            let _ = Syscalls::write(STDOUT, b"\x08 \x08");
                        }
                    }
                    0x20..=0x7e => {
                        buf.push(ch);
                        let _ = Syscalls::write(STDOUT, &byte);
                    }
                    _ => {}
                }
            }
            Err(_) => {
                let _ = Syscalls::yield_now();
            }
        }
    }

    String::from_utf8(buf).unwrap_or_default()
}

fn split_args(line: &str) -> Vec<&str> {
    line.split_ascii_whitespace().collect()
}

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

fn resolve_cd_target(arg: &str) -> String {
    if arg == "-" {
        return env::get("OLDPWD")
            .filter(|s| !s.is_empty())
            .map(|s| normalize_path(&s))
            .unwrap_or_else(|| String::from("/"));
    }
    if arg == "~" {
        return env::get("HOME")
            .filter(|s| !s.is_empty())
            .map(|s| normalize_path(&s))
            .unwrap_or_else(|| String::from("/"));
    }
    if let Some(rest) = arg.strip_prefix("~/") {
        let mut full = env::get("HOME")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("/"));
        full.push('/');
        full.push_str(rest);
        return normalize_path(&full);
    }
    if arg.starts_with('/') {
        return normalize_path(arg);
    }
    let mut full = env::get("PWD")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("/"));
    full.push('/');
    full.push_str(arg);
    normalize_path(&full)
}

fn format_prompt_path() -> String {
    let pwd = env::get("PWD")
        .filter(|s| !s.is_empty())
        .map(|s| normalize_path(&s))
        .unwrap_or_else(|| String::from("/"));

    if let Some(home) = env::get("HOME")
        .filter(|s| !s.is_empty())
        .map(|s| normalize_path(&s))
        && home != "/"
    {
        if pwd == home {
            return String::from("~");
        }
        if let Some(rest) = pwd.strip_prefix(&home)
            && rest.starts_with('/')
        {
            return format!("~{}", rest);
        }
    }

    pwd
}

fn build_prompt() -> String {
    let user = env::get("USER")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("root"));
    let host = env::get("HOSTNAME")
        .filter(|s| !s.is_empty())
        .or_else(|| env::get("HOST").filter(|s| !s.is_empty()))
        .unwrap_or_else(|| String::from("goethite"));
    let path = format_prompt_path();
    let suffix = if user == "root" { '#' } else { '$' };
    format!("[{}@{} {}]{} ", user, host, path, suffix)
}

fn run_external(argv: &[&str]) {
    let cmd = argv[0];

    match Syscalls::spawn_process() {
        Ok(0) => {
            if cmd.starts_with('/') {
                if let Err(err) = env::execve(cmd, argv) {
                    eprintln!("sh: {}: {:?}", cmd, err);
                    exit(127);
                }
            } else {
                let path_var = env::get("PATH").unwrap_or_else(|| String::from("/"));
                let mut last_err = PosixErrno::ENOENT;
                for dir in path_var.split(':').filter(|d| !d.is_empty()) {
                    let mut full = String::from(dir);
                    if !full.ends_with('/') {
                        full.push('/');
                    }
                    full.push_str(cmd);
                    match env::execve(&full, argv) {
                        Ok(_) => unreachable!(),
                        Err(err) => last_err = err,
                    }
                }
                eprintln!("sh: {}: {:?}", cmd, last_err);
                exit(127);
            }
        }
        Ok(child_tid) => loop {
            match Syscalls::wait(child_tid) {
                Ok(_) => break,
                Err(PosixErrno::EAGAIN) => {
                    let _ = Syscalls::yield_now();
                }
                Err(err) => {
                    eprintln!("sh: wait failed: {:?}", err);
                    break;
                }
            }
        },
        Err(err) => {
            eprintln!("sh: spawn_process failed: {:?}", err);
        }
    }
}

#[unsafe(no_mangle)]
pub fn main() {
    println!("goethite shell (type 'help' for commands)");

    loop {
        print!("{}", build_prompt());
        let line = read_line();

        let argv = split_args(&line);
        if argv.is_empty() {
            continue;
        }

        match argv[0] {
            "help" => {
                println!(
                    "Built-in commands: help, pwd, cd [dir], env, export KEY=VAL, unset KEY, exit"
                );
                println!(
                    "External tools:    ls [dir], cat <file>..., echo [args...], hello, reboot"
                );
            }
            "pwd" => {
                let pwd = env::get("PWD").unwrap_or_else(|| String::from("/"));
                println!("{}", pwd);
            }
            "cd" => {
                let target = if argv.len() >= 2 {
                    resolve_cd_target(argv[1])
                } else {
                    env::get("HOME")
                        .filter(|s| !s.is_empty())
                        .map(|s| normalize_path(&s))
                        .unwrap_or_else(|| String::from("/"))
                };
                if let Some(old) = env::get("PWD") {
                    env::set("OLDPWD", old);
                }
                env::set("PWD", target);
            }
            "env" => {
                for (k, v) in env::vars() {
                    println!("{}={}", k, v);
                }
            }
            "export" => {
                if argv.len() < 2 {
                    eprintln!("usage: export KEY=VALUE");
                } else {
                    for &item in &argv[1..] {
                        if let Some((k, v)) = item.split_once('=') {
                            if !k.is_empty() {
                                env::set(k, v);
                            }
                        } else {
                            eprintln!("export: expected KEY=VALUE, got '{}'", item);
                        }
                    }
                }
            }
            "unset" => {
                if argv.len() < 2 {
                    eprintln!("usage: unset KEY...");
                } else {
                    for &k in &argv[1..] {
                        let _ = env::remove(k);
                    }
                }
            }
            "exit" => {
                println!("bye");
                exit(0);
            }
            _ => run_external(&argv),
        }
    }
}
