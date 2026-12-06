//! `wordfreq [-n N] [FILE]...` — print the N most frequent words.
//!
//! Demonstrates a JadeBox plugin: arguments, environment, the sandbox
//! filesystem (`fs`), stdin via `std`, and stdout via `println!`.

use jadebox_plugin_sdk::{export_command, fs, getenv, EnvVar, Guest};
use std::collections::HashMap;
use std::io::Read;

struct WordFreq;

impl Guest for WordFreq {
    fn run(args: Vec<String>, env: Vec<EnvVar>, _cwd: String) -> u8 {
        let mut top = getenv(&env, "WORDFREQ_TOP").and_then(|v| v.parse().ok()).unwrap_or(10usize);
        let mut files = Vec::new();
        let mut it = args.iter().skip(1);
        while let Some(a) = it.next() {
            match a.as_str() {
                "-n" => match it.next().and_then(|v| v.parse().ok()) {
                    Some(n) => top = n,
                    None => {
                        eprintln!("wordfreq: -n needs a number");
                        return 2;
                    }
                },
                "-h" | "--help" => {
                    println!("usage: wordfreq [-n N] [FILE]...");
                    return 0;
                }
                f => files.push(f.to_string()),
            }
        }
        let mut text = String::new();
        if files.is_empty() {
            let _ = std::io::stdin().read_to_string(&mut text);
        }
        for f in &files {
            match fs::read_to_string(f) {
                Ok(t) => text.push_str(&t),
                Err(e) => {
                    eprintln!("wordfreq: {}: {}", f, e);
                    return 1;
                }
            }
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for w in text.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()) {
            *counts.entry(w.to_lowercase()).or_default() += 1;
        }
        let mut v: Vec<_> = counts.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (w, n) in v.into_iter().take(top) {
            println!("{:>7} {}", n, w);
        }
        0
    }
}

export_command!(WordFreq);
