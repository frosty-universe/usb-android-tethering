//! The driver is a binary crate, so its parsers are copied out of `../src` at build time and
//! compiled here. That reaches private items without USB, macOS APIs or changes to the driver.

use std::{env, fs, path::Path};

/// Line range of the top-level item starting with `head`, with its comments and attributes.
/// Relies on rustfmt: a multi-line item ends with a `}` at column 0.
fn item(lines: &[&str], head: &str, file: &str) -> (usize, usize) {
    let at = lines
        .iter()
        .position(|l| l.starts_with(head))
        .unwrap_or_else(|| panic!("fuzz/build.rs: `{head}` not found in src/{file}; update it"));
    let mut start = at;
    while start > 0 && (lines[start - 1].starts_with("#[") || lines[start - 1].starts_with("///")) {
        start -= 1;
    }
    let end = if lines[at].ends_with(';') {
        at
    } else {
        at + lines[at..]
            .iter()
            .position(|&l| l == "}")
            .expect("closing brace")
    };
    (start, end + 1)
}

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let write = |file: &str, text: String| fs::write(Path::new(&out).join(file), text).unwrap();
    let read = |file: &str| {
        let path = format!("../src/{file}");
        println!("cargo::rerun-if-changed={path}");
        fs::read_to_string(path).unwrap()
    };

    // Whole modules, minus their tests and the parts that talk to USB or the running link.
    let without: &[(&str, &[&str])] = &[
        ("net.rs", &[]),
        ("ncm.rs", &["use rusb::", "pub fn setup("]),
        (
            "rndis.rs",
            &[
                "use rusb::",
                "use crate::tether::",
                "struct Control<",
                "impl Control<",
                "pub fn initialize(",
            ],
        ),
        (
            "dhcp.rs",
            &["use crate::tether::", "fn broadcast(", "pub fn acquire("],
        ),
    ];
    for &(file, drop) in without {
        let text = read(file);
        let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
        let mut lines: Vec<&str> = code.lines().filter(|l| !l.starts_with("//!")).collect();
        for head in drop {
            let (a, b) = item(&lines, head, file);
            lines.drain(a..b);
        }
        write(file, lines.join("\n"));
    }

    // Single items from modules that otherwise cannot build here.
    let only: &[(&str, &[&str])] = &[
        ("feth.rs", &["fn parse_bpf(", "fn u32_at(", "fn u16_at("]),
        (
            "usbnet.rs",
            &[
                "fn cs_descriptors(",
                "fn union_data_interface(",
                "type Key",
                "fn parse_ioreg(",
                "fn has_interface(",
                "pub enum Framing",
                "const ETHERNET_MTU",
                "impl Framing",
            ],
        ),
    ];
    for &(file, keep) in only {
        let text = read(file);
        let lines: Vec<&str> = text.lines().collect();
        let mut code = Vec::new();
        for head in keep {
            let (a, b) = item(&lines, head, file);
            code.extend_from_slice(&lines[a..b]);
        }
        write(file, code.join("\n"));
    }
}
